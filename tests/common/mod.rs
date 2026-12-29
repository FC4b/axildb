//! What several test files share.

use std::time::{Duration, Instant};

/// Run `open` again while the database is busy, for up to 5 s. The tests of a
/// file run on many threads of one process, and a program that one of them
/// starts gets copies of all files that are open just then. The lock belongs to
/// the open file, so a database another test has closed since stays locked until
/// that program runs. One that stays busy still fails the test.
pub fn when_free<T>(mut open: impl FnMut() -> axildb::Result<T>) -> axildb::Result<T> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match open() {
            Err(e) if e.is_busy() && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            result => return result,
        }
    }
}
