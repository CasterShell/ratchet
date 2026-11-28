//! The watchdog: exit 0 at the internal deadline. OWNER C.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Set once the main thread has a decision and is about to write it.
static DISARMED: AtomicBool = AtomicBool::new(false);

/// Starts a detached thread that, after `deadline`, runs `on_expire` (to
/// record the fail-open; it must be quick and must not panic) and then
/// terminates the process with exit code 0 and no output. Children started
/// through `git.rs` carry their own deadline and are killed there.
pub fn arm(deadline: Duration, on_expire: Box<dyn FnOnce() + Send + 'static>) {
    let spawned = std::thread::Builder::new().name("ratchet-watchdog".into()).spawn(move || {
        std::thread::sleep(deadline);
        if DISARMED.load(Ordering::SeqCst) {
            return;
        }
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(on_expire));
        if DISARMED.load(Ordering::SeqCst) {
            return;
        }
        std::process::exit(0);
    });
    // Without a watchdog thread the harness timeout is the only bound; the
    // work itself is still correct, so carry on.
    drop(spawned);
}

/// Stops the watchdog from ending the process. Call it once the decision is
/// made, just before writing the output, so that a decision is never cut
/// off half written.
pub fn disarm() {
    DISARMED.store(true, Ordering::SeqCst);
}
