fn main() -> std::process::ExitCode {
    agend_holder_poc::run(std::env::args_os().skip(1).collect())
}
