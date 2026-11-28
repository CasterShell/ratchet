//! The hook entry as a standalone program, so this crate's tests can check
//! the exit discipline of a real process. The shipped entry is
//! `ratchet hook <event>` in `ratchet-cli`, which calls the same function.
#![forbid(unsafe_code)]

fn main() {
    let mut args = std::env::args().skip(1);
    let event = args.next().unwrap_or_default();
    let rest: Vec<String> = args.collect();
    ratchet_hook::main_entry(&event, &rest);
}
