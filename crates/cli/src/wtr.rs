use std::io::{self, IsTerminal, Write};

use termcolor::{HyperlinkSpec, WriteColor};

/// A block buffered writer to stdout whose buffer grows as it's being used.
///
/// Every flush costs up to two system calls, since `std::io::Stdout` is itself
/// line buffered: it writes everything up to the last line terminator first and
/// the remaining bytes later. So a big buffer is better when there is a lot of
/// output. But a big buffer also delays the first results, which matters for
/// commands like `rg foo | head`. So this starts with the same size used by the
/// standard library and doubles it after every flush, up to a limit.
#[derive(Debug)]
struct GrowingWriter {
    buf: Vec<u8>,
    limit: usize,
    out: io::Stdout,
}

impl GrowingWriter {
    const MIN: usize = 8 * (1 << 10);
    const MAX: usize = 64 * (1 << 10);

    fn stdout() -> GrowingWriter {
        GrowingWriter {
            buf: Vec::with_capacity(Self::MIN),
            limit: Self::MIN,
            out: io::stdout(),
        }
    }

    /// Write the bytes buffered so far, and leave the buffer empty even if
    /// writing them fails.
    fn flush_buf(&mut self) -> io::Result<()> {
        if self.buf.is_empty() {
            return Ok(());
        }
        let result = self.out.write_all(&self.buf);
        self.buf.clear();
        result
    }

    #[cold]
    #[inline(never)]
    fn write_cold(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.flush_buf()?;
        self.limit = (2 * self.limit).min(Self::MAX);
        if buf.len() >= self.limit {
            return self.out.write(buf);
        }
        self.buf.reserve_exact(self.limit);
        self.buf.extend_from_slice(buf);
        Ok(buf.len())
    }
}

impl io::Write for GrowingWriter {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.buf.len() + buf.len() > self.limit {
            return self.write_cold(buf);
        }
        self.buf.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.flush_buf()?;
        self.out.flush()
    }
}

impl Drop for GrowingWriter {
    fn drop(&mut self) {
        // Like `std::io::BufWriter`, ignore errors when dropped.
        let _ = self.flush_buf();
    }
}

/// A writer that supports coloring with either line or block buffering.
#[derive(Debug)]
pub struct StandardStream(StandardStreamKind);

/// Returns a possibly buffered writer to stdout for the given color choice.
///
/// The writer returned is either line buffered or block buffered. The decision
/// between these two is made automatically based on whether a tty is attached
/// to stdout or not. If a tty is attached, then line buffering is used.
/// Otherwise, block buffering is used. In general, block buffering is more
/// efficient, but may increase the time it takes for the end user to see the
/// first bits of output.
///
/// If you need more fine grained control over the buffering mode, then use one
/// of `stdout_buffered_line` or `stdout_buffered_block`.
///
/// The color choice given is passed along to the underlying writer. To
/// completely disable colors in all cases, use `ColorChoice::Never`.
pub fn stdout(color_choice: termcolor::ColorChoice) -> StandardStream {
    if std::io::stdout().is_terminal() {
        stdout_buffered_line(color_choice)
    } else {
        stdout_buffered_block(color_choice)
    }
}

/// Returns a line buffered writer to stdout for the given color choice.
///
/// This writer is useful when printing results directly to a tty such that
/// users see output as soon as it's written. The downside of this approach
/// is that it can be slower, especially when there is a lot of output.
///
/// You might consider using [`stdout`] instead, which chooses the buffering
/// strategy automatically based on whether stdout is connected to a tty.
pub fn stdout_buffered_line(
    color_choice: termcolor::ColorChoice,
) -> StandardStream {
    let out = termcolor::StandardStream::stdout(color_choice);
    StandardStream(StandardStreamKind::LineBuffered(out))
}

/// Returns a block buffered writer to stdout for the given color choice.
///
/// This writer is useful when printing results to a file since it amortizes
/// the cost of writing data. The downside of this approach is that it can
/// increase the latency of display output when writing to a tty.
///
/// You might consider using [`stdout`] instead, which chooses the buffering
/// strategy automatically based on whether stdout is connected to a tty.
pub fn stdout_buffered_block(
    color_choice: termcolor::ColorChoice,
) -> StandardStream {
    // termcolor doesn't provide a way to change its buffer. So let it decide
    // whether and how to do coloring, and then use our own buffer unless
    // coloring requires the Windows console APIs.
    let out = termcolor::BufferedStandardStream::stdout(color_choice);
    StandardStream(if !out.supports_color() {
        StandardStreamKind::BlockNoColor(termcolor::NoColor::new(
            GrowingWriter::stdout(),
        ))
    } else if out.supports_hyperlinks() {
        StandardStreamKind::BlockAnsi(termcolor::Ansi::new(
            GrowingWriter::stdout(),
        ))
    } else {
        StandardStreamKind::BlockBuffered(out)
    })
}

#[derive(Debug)]
enum StandardStreamKind {
    LineBuffered(termcolor::StandardStream),
    BlockBuffered(termcolor::BufferedStandardStream),
    BlockNoColor(termcolor::NoColor<GrowingWriter>),
    BlockAnsi(termcolor::Ansi<GrowingWriter>),
}

impl io::Write for StandardStream {
    #[inline]
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        use self::StandardStreamKind::*;

        match self.0 {
            LineBuffered(ref mut w) => w.write(buf),
            BlockBuffered(ref mut w) => w.write(buf),
            BlockNoColor(ref mut w) => w.write(buf),
            BlockAnsi(ref mut w) => w.write(buf),
        }
    }

    #[inline]
    fn flush(&mut self) -> io::Result<()> {
        use self::StandardStreamKind::*;

        match self.0 {
            LineBuffered(ref mut w) => w.flush(),
            BlockBuffered(ref mut w) => w.flush(),
            BlockNoColor(ref mut w) => w.flush(),
            BlockAnsi(ref mut w) => w.flush(),
        }
    }
}

impl termcolor::WriteColor for StandardStream {
    #[inline]
    fn supports_color(&self) -> bool {
        use self::StandardStreamKind::*;

        match self.0 {
            LineBuffered(ref w) => w.supports_color(),
            BlockBuffered(ref w) => w.supports_color(),
            BlockNoColor(ref w) => w.supports_color(),
            BlockAnsi(ref w) => w.supports_color(),
        }
    }

    #[inline]
    fn supports_hyperlinks(&self) -> bool {
        use self::StandardStreamKind::*;

        match self.0 {
            LineBuffered(ref w) => w.supports_hyperlinks(),
            BlockBuffered(ref w) => w.supports_hyperlinks(),
            BlockNoColor(ref w) => w.supports_hyperlinks(),
            BlockAnsi(ref w) => w.supports_hyperlinks(),
        }
    }

    #[inline]
    fn set_color(&mut self, spec: &termcolor::ColorSpec) -> io::Result<()> {
        use self::StandardStreamKind::*;

        match self.0 {
            LineBuffered(ref mut w) => w.set_color(spec),
            BlockBuffered(ref mut w) => w.set_color(spec),
            BlockNoColor(ref mut w) => w.set_color(spec),
            BlockAnsi(ref mut w) => w.set_color(spec),
        }
    }

    #[inline]
    fn set_hyperlink(&mut self, link: &HyperlinkSpec) -> io::Result<()> {
        use self::StandardStreamKind::*;

        match self.0 {
            LineBuffered(ref mut w) => w.set_hyperlink(link),
            BlockBuffered(ref mut w) => w.set_hyperlink(link),
            BlockNoColor(ref mut w) => w.set_hyperlink(link),
            BlockAnsi(ref mut w) => w.set_hyperlink(link),
        }
    }

    #[inline]
    fn reset(&mut self) -> io::Result<()> {
        use self::StandardStreamKind::*;

        match self.0 {
            LineBuffered(ref mut w) => w.reset(),
            BlockBuffered(ref mut w) => w.reset(),
            BlockNoColor(ref mut w) => w.reset(),
            BlockAnsi(ref mut w) => w.reset(),
        }
    }

    #[inline]
    fn is_synchronous(&self) -> bool {
        use self::StandardStreamKind::*;

        match self.0 {
            LineBuffered(ref w) => w.is_synchronous(),
            BlockBuffered(ref w) => w.is_synchronous(),
            BlockNoColor(ref w) => w.is_synchronous(),
            BlockAnsi(ref w) => w.is_synchronous(),
        }
    }
}
