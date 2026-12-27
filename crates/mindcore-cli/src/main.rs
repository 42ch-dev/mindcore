/// Extra stack for the CLI worker thread: debug builds of the command-dispatch futures exceed
/// Windows' 1 MiB default main-thread stack.
const WORKER_STACK_SIZE: usize = 16 * 1024 * 1024;

fn main() {
    let exit_code = match std::thread::Builder::new()
        .name("mindcore-cli".to_owned())
        .stack_size(WORKER_STACK_SIZE)
        .spawn(mindcore_cli::run)
    {
        Ok(handle) => handle.join().unwrap_or(1),
        // Fallback: still run on the process main thread if the worker cannot be spawned.
        Err(_) => mindcore_cli::run(),
    };
    std::process::exit(exit_code);
}
