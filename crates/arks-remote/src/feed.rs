//! Run a program on a whole buffer: input on its stdin, output from its stdout.

use std::io::{ErrorKind, Read, Result, Write};
use std::process::{Child, Output};

/// Give `input` to `child` and collect what it writes.
///
/// The input is written by a thread of its own. A program that answers while
/// it still reads fills its output pipe, and would wait for a reader while we
/// wait for it to read on.
///
/// A program may stop reading early (`head -c 1`); that is no error, its exit
/// status tells whether it failed. `child` needs a piped stdin and stdout.
///
/// For the crates of this workspace, not part of the published API.
#[doc(hidden)]
pub fn feed_and_wait(child: &mut Child, input: &[u8]) -> Result<Output> {
    let stdin = child.stdin.take();
    let stdout = child.stdout.take();
    let mut answer = Vec::new();
    let (written, read) = std::thread::scope(|scope| {
        let writer = stdin.map(|mut pipe| scope.spawn(move || pipe.write_all(input)));
        let read = stdout.map_or(Ok(0), |mut pipe| pipe.read_to_end(&mut answer));
        let written = match writer.map(|w| w.join()) {
            None => Ok(()),
            Some(Ok(result)) => result,
            Some(Err(panic)) => std::panic::resume_unwind(panic),
        };
        (written, read)
    });
    let status = child.wait()?;
    read?;
    match written {
        Err(e) if e.kind() != ErrorKind::BrokenPipe => Err(e),
        _ => Ok(Output {
            status,
            stdout: answer,
            stderr: Vec::new(),
        }),
    }
}
