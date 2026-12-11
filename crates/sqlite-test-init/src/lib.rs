//! Link this dev-dependency with `use sqlite_test_init as _;` in SQLite test
//! harnesses, including integration test roots. Each harness has its own SQLite
//! state and may connect through SQLx directly.

use ctor::ctor;
use libsqlite3_sys::{SQLITE_CONFIG_MEMSTATUS, SQLITE_OK, sqlite3_config};

#[ctor(unsafe)]
fn disable_sqlite_memory_status() {
    // SAFETY: This test-only constructor runs before the harness can start
    // threads or open SQLite. MEMSTATUS takes one C int and must be set
    // before SQLite initializes.
    if unsafe { sqlite3_config(SQLITE_CONFIG_MEMSTATUS, 0) } != SQLITE_OK {
        // Rust I/O and panic handling are not available before main.
        let message =
            b"sqlite-test-init: unable to disable SQLite memory status before initialization\n";
        // SAFETY: The message is valid for the full byte count written to stderr.
        unsafe {
            libc::write(2, message.as_ptr().cast(), message.len() as _);
            libc::abort();
        }
    }
}
