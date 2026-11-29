//! Purity fixture: a pure crate that reads the clock, the filesystem, the network and OS
//! randomness, the environment, the parent process and the thread, spawns a thread (scoped too),
//! prints and keeps a HashMap.
//! `ci/must-reject.sh` requires clippy to refuse it. Its header matches the pure crates' lib.rs.

// Purity (LED-15): forbid, so an inner #[allow] cannot switch these off.
#![forbid(unsafe_code)]
#![forbid(clippy::disallowed_methods, clippy::disallowed_types)]
#![forbid(clippy::print_stdout, clippy::print_stderr, clippy::dbg_macro)]

pub fn reads_the_clock() -> std::time::SystemTime {
    std::time::SystemTime::now()
}

pub fn reads_a_file() -> std::io::Result<Vec<u8>> {
    std::fs::read("x")
}

pub fn holds_a_socket(_socket: std::net::TcpStream) {}

pub fn spawns_a_thread() -> bool {
    std::thread::spawn(|| ()).thread().name().is_some()
}

pub fn reads_os_randomness() -> Result<u64, getrandom::Error> {
    getrandom::u64()
}

pub fn checks_a_path() -> bool {
    std::path::Path::new("x").exists()
}

pub fn prints() {
    println!("x");
}

pub fn keeps_a_hash_map() -> usize {
    std::collections::HashMap::<u8, u8>::default().len()
}

pub fn reads_the_environment() -> usize {
    std::env::vars_os().count()
}

pub fn reads_the_temporary_directory() -> std::path::PathBuf {
    std::env::temp_dir()
}

pub fn reads_the_process() -> usize {
    let home = std::env::home_dir().is_some();
    let exe = std::env::current_exe().is_ok();
    std::env::args().count()
        + std::env::args_os().count()
        + std::process::id() as usize
        + usize::from(home)
        + usize::from(exe)
}

pub fn reads_the_parent_process() -> u32 {
    std::os::unix::process::parent_id()
}

pub fn reads_the_thread() {
    let _id = std::thread::current().id();
}

pub fn holds_a_thread_id(_id: std::thread::ThreadId) {}

pub fn reads_the_parallelism() -> bool {
    std::thread::available_parallelism().is_ok()
}

pub fn prints_a_thread(thread: &std::thread::Thread) -> String {
    format!("{thread:?}")
}

pub fn holds_a_join_handle(_handle: std::thread::JoinHandle<()>) {}

pub fn prints_a_scope(scope: &std::thread::Scope<'_, '_>) -> String {
    format!("{scope:?}")
}

pub fn holds_a_scoped_join_handle(_handle: std::thread::ScopedJoinHandle<'_, ()>) {}

// The handle's type is inferred, so only the method ban catches it.
pub fn reads_a_scoped_thread() -> bool {
    std::thread::scope(|scope| scope.spawn(|| ()).thread().name().is_some())
}
