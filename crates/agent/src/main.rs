use agent::cli::{exit_from_result, run_from};

fn main() -> std::process::ExitCode {
    common::init_structured_logging();
    exit_from_result(run_from(std::env::args()))
}
