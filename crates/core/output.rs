/*!
Defines a writer that lets many threads print to stdout cheaply.
*/

use std::{
    io::{self, Write},
    sync::{Condvar, Mutex, MutexGuard},
};

/// The number of pending bytes after which threads wait for the output to be
/// written before adding more to it.
///
/// This bounds the memory used when stdout is slower than searching.
const MAX_PENDING: usize = 1 << 20;

/// A writer for printing the results of searches done by multiple threads.
///
/// Each result is printed contiguously. Results never interleave.
///
/// Writing the result of every file with its own system call, while holding a
/// lock on stdout, makes threads wait for each other when many files have a
/// small amount of output. Instead, a thread adds its result to a shared
/// buffer. If no other thread is writing, then it writes that buffer to
/// stdout. Otherwise, the thread that is already writing takes care of it
/// before it returns. So results are never held back when stdout is idle, and
/// are written in groups when it isn't.
#[derive(Debug)]
pub(crate) struct ParallelWriter<W> {
    state: Mutex<State>,
    /// Notified every time the pending bytes are taken by the writing thread.
    taken: Condvar,
    wtr: Mutex<W>,
    separator: Option<Vec<u8>>,
}

#[derive(Debug, Default)]
struct State {
    pending: Vec<u8>,
    /// Whether anything has been printed so far.
    printed: bool,
    /// Whether a thread is currently writing.
    writing: bool,
    /// Whether writing failed because the other end of a pipe was closed.
    broken_pipe: bool,
}

impl<W: Write> ParallelWriter<W> {
    /// Create a new writer that puts the given separator, if any, between
    /// results. A line feed is always written after the separator.
    pub(crate) fn new(wtr: W, separator: Option<Vec<u8>>) -> Self {
        ParallelWriter {
            state: Mutex::new(State::default()),
            taken: Condvar::new(),
            wtr: Mutex::new(wtr),
            separator,
        }
    }

    /// Print the given result.
    ///
    /// This may return before the result is written, but only if another
    /// thread is going to write it. An error may have been caused by results
    /// of other threads.
    pub(crate) fn print(&self, buf: &[u8]) -> io::Result<()> {
        if buf.is_empty() {
            return Ok(());
        }
        let mut state = self.lock();
        while state.writing
            && !state.broken_pipe
            && state.pending.len() >= MAX_PENDING
        {
            state = self.taken.wait(state).unwrap();
        }
        if state.broken_pipe {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if state.printed {
            if let Some(ref sep) = self.separator {
                state.pending.extend_from_slice(sep);
                state.pending.push(b'\n');
            }
        }
        state.printed = true;
        state.pending.extend_from_slice(buf);
        if state.writing {
            return Ok(());
        }

        state.writing = true;
        let mut wtr = self.wtr.lock().unwrap();
        let mut chunk = vec![];
        let mut result = Ok(());
        while !state.pending.is_empty() {
            chunk.clear();
            std::mem::swap(&mut chunk, &mut state.pending);
            self.taken.notify_all();
            drop(state);

            let written = wtr.write_all(&chunk).and_then(|()| wtr.flush());
            state = self.lock();
            if let Err(err) = written {
                if err.kind() == io::ErrorKind::BrokenPipe {
                    state.broken_pipe = true;
                    state.pending.clear();
                    self.taken.notify_all();
                }
                result = Err(err);
            }
        }
        state.writing = false;
        result
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separator_between_results() {
        let wtr = ParallelWriter::new(vec![], Some(b"--".to_vec()));
        for buf in ["a\n", "", "b\n", "c\n"] {
            wtr.print(buf.as_bytes()).unwrap();
        }
        let got = wtr.wtr.into_inner().unwrap();
        assert_eq!("a\n--\nb\n--\nc\n", String::from_utf8(got).unwrap());
    }

    #[test]
    fn results_do_not_interleave() {
        const THREADS: usize = 8;
        const RESULTS: usize = 500;

        // Big enough to also make threads wait for the pending bytes.
        let result = |t: usize, i: usize| format!("{t}:{i};").repeat(500);
        let wtr = ParallelWriter::new(vec![], Some(b"".to_vec()));
        std::thread::scope(|s| {
            for t in 0..THREADS {
                let wtr = &wtr;
                s.spawn(move || {
                    for i in 0..RESULTS {
                        wtr.print(result(t, i).as_bytes()).unwrap();
                    }
                });
            }
        });

        let got = String::from_utf8(wtr.wtr.into_inner().unwrap()).unwrap();
        let mut next = [0; THREADS];
        for line in got.lines() {
            let (t, _) = line.split_once(':').unwrap();
            let t: usize = t.parse().unwrap();
            // Results of the same thread are printed in order.
            assert_eq!(line, result(t, next[t]));
            next[t] += 1;
        }
        assert_eq!([RESULTS; THREADS], next);
    }

    #[test]
    fn broken_pipe_is_sticky() {
        struct Broken;
        impl Write for Broken {
            fn write(&mut self, _: &[u8]) -> io::Result<usize> {
                Err(io::ErrorKind::BrokenPipe.into())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let wtr = ParallelWriter::new(Broken, None);
        for _ in 0..2 {
            let err = wtr.print(b"a\n").unwrap_err();
            assert_eq!(io::ErrorKind::BrokenPipe, err.kind());
        }
        wtr.print(b"").unwrap();
    }
}
