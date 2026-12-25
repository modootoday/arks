//! The last part of an SSH session, after the server has sent the exit status, the end of its
//! data and its close message.
//!
//! RFC 4254, section 5.3: the end-of-data message (`SSH_MSG_CHANNEL_EOF`) of one side needs no
//! answer and leaves the channel open; `SSH_MSG_CHANNEL_CLOSE` is answered with the same
//! message, and a side may count the channel as closed only when it has sent and received one.
//! A client then disconnects. When the socket is closed before that, what the client still
//! sends is answered with a reset, and it reports a failure for a command that succeeded.

use std::time::{Duration, Instant};

const CLOSE: u8 = 97;

/// How long a client that has not closed the channel may stay silent. It has to take what is on
/// its way first and to answer over its network, and a lost packet is sent again within seconds.
const SILENT: Duration = Duration::from_secs(10);
/// After this time no further message is read, also when the client has not closed the channel.
const WHOLE: Duration = Duration::from_secs(30);
/// The same after the close message of the client: a disconnect message may follow. The session
/// is complete by then.
const AFTER_CLOSE: Duration = Duration::from_millis(500);

/// Reads up to the close message of the client. `read` waits for the next message for at most
/// the time that it is given, and returns `None` when there is none.
pub(super) fn wait_for_the_close(read: impl FnMut(Duration) -> Option<Vec<u8>>) {
    read_on(WHOLE, read, |message| message.first() == Some(&CLOSE));
}

/// Reads until the client has left. The server has said before that it sends no more, so that a
/// client that wants to go on makes a new connection at once.
pub(super) fn wait_for_the_end(read: impl FnMut(Duration) -> Option<Vec<u8>>) {
    read_on(AFTER_CLOSE, read, |_| false);
}

fn read_on(
    whole: Duration,
    mut read: impl FnMut(Duration) -> Option<Vec<u8>>,
    is_last: impl Fn(&[u8]) -> bool,
) {
    let last = Instant::now() + whole;
    loop {
        let left = last.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        match read(left.min(SILENT)) {
            Some(message) if !is_last(&message) => {}
            _ => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gives the messages one after the other; returns how many were read.
    fn read_from(messages: &[u8], wait: fn(&mut dyn FnMut(Duration) -> Option<Vec<u8>>)) -> usize {
        let mut next = messages.iter();
        let mut read = 0;
        wait(&mut |time| {
            assert!(!time.is_zero() && time <= SILENT);
            let message = next.next()?;
            read += 1;
            Some(vec![*message, 0, 0, 0, 0])
        });
        read
    }

    #[test]
    fn the_end_of_data_is_not_the_close() {
        // Window, data, end of data, close; the disconnect message is left for later.
        let messages = [93, 94, 96, 97, 1];
        assert_eq!(read_from(&messages, |read| wait_for_the_close(read)), 4);
        assert_eq!(read_from(&messages[4..], |read| wait_for_the_end(read)), 1);
    }

    #[test]
    fn many_messages_before_the_close_are_all_read() {
        let mut messages = vec![94; 200];
        messages.extend([96, 97, 1]);
        assert_eq!(read_from(&messages, |read| wait_for_the_close(read)), 202);
    }

    #[test]
    fn after_the_close_the_server_leaves_in_a_moment() {
        let begin = Instant::now();
        wait_for_the_end(|_| Some(vec![2]));
        assert!(begin.elapsed() < Duration::from_secs(5));
    }
}
