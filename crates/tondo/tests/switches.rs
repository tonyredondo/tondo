//! No address of a thread-local outlives a switch of its task. A task may
//! go on on another thread after any call that switches it out, and the
//! compiler may take a thread-local's address once in a function and use it
//! after such a call, where it is the thread's the task left. workers.rs
//! holds which thread-locals the runtime keeps; this holds, with `tondo asm
//! --runtime --thread-locals` (crates/tondo/src/thread_locals.rs), that the
//! machine code of the runtime this `tondo` links uses none of their
//! addresses past a call that may switch the task, but where the runtime's
//! state allows it.

mod common;

#[test]
fn no_address_of_a_thread_local_outlives_a_switch() {
    let run = |json: bool| {
        let mut command = common::command(env!("CARGO_BIN_EXE_tondo"));
        command.args(["asm", "--runtime", "--thread-locals"]);
        if json {
            command.arg("--json");
        }
        command.output().unwrap()
    };
    let output = run(true);
    let data: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|e| {
        panic!("{e}: {}{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr))
    });
    let found = &data["thread_locals"];
    assert!(found["functions"].as_u64().unwrap() > 1000, "the check read too few of the runtime's functions: {found}");
    assert!(found["reading"].as_u64().unwrap() > 0 && found["switching"].as_u64().unwrap() > 0, "{found}");
    if !output.status.success() || data["ok"] != true {
        let text = run(false);
        let ships = common::with_the_runtime_that_ships("switches", "no_address_of_a_thread_local_outlives_a_switch");
        panic!("{}{}{ships}", String::from_utf8_lossy(&text.stdout), String::from_utf8_lossy(&text.stderr));
    }
}
