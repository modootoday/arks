//! Places where a test does the work of another program.
//!
//! What two programs do to each other depends on the moment. A test cannot
//! wait for it, so the code names it here; outside of tests this is nothing.

#[cfg(not(all(test, unix)))]
pub(crate) fn reached(_name: &str) {}

#[cfg(all(test, unix))]
pub(crate) use test::{at, reached};

#[cfg(all(test, unix))]
mod test {
    use std::cell::RefCell;

    type Work = Box<dyn FnOnce()>;

    thread_local! {
        static NEXT: RefCell<Option<(&'static str, usize, Work)>> = const { RefCell::new(None) };
    }

    /// Do `work` when this thread reaches `name` for the `nth` time, from 1.
    pub(crate) fn at(name: &'static str, nth: usize, work: impl FnOnce() + 'static) {
        NEXT.set(Some((name, nth, Box::new(work))));
    }

    pub(crate) fn reached(name: &str) {
        let work = match NEXT.take() {
            Some((n, 1, work)) if n == name => work,
            Some((n, left, work)) => {
                NEXT.set(Some((n, left - usize::from(n == name), work)));
                return;
            }
            None => return,
        };
        work();
    }
}
