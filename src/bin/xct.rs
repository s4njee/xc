fn main() {
    let code = match xc::tarcli::run(std::env::args_os().skip(1).collect()) {
        Ok(code) => code,
        Err(error) if xc::tarcli::is_archive_output_broken_pipe(&error) => {
            // Rust ignores SIGPIPE by default. For archive output GNU tar
            // terminates quietly with the original pipeline signal instead.
            // SAFETY: SIGPIPE is a valid signal and SIG_DFL is its default handler.
            unsafe {
                libc::signal(libc::SIGPIPE, libc::SIG_DFL);
                libc::raise(libc::SIGPIPE);
            }
            128 + libc::SIGPIPE
        }
        Err(error) => {
            eprintln!("xct: {error:#}");
            if let Some(code) = xc::tarcli::usage_exit_code(&error) {
                eprintln!("Try 'xct --help' or 'xct --usage' for more information.");
                code
            } else {
                2
            }
        }
    };
    std::process::exit(code);
}
