//! Quiet end of commands when nothing reads their output any more, as in
//! `chabeau --version | head -1`.

use std::panic;

/// The status shells report for programs that end because of a closed pipe.
const CLOSED_PIPE_STATUS: i32 = 141;

/// `println!` panics when it can't write. Ends the program without a message in
/// that case, and leaves all other panics as they are.
///
/// Restoring the default action of `SIGPIPE` would be shorter, but would also end
/// the chat when an MCP server that it writes to stops.
pub(super) fn exit_quietly_when_output_is_closed() {
    let default_hook = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if info.payload_as_str().is_some_and(is_failed_print) {
            std::process::exit(CLOSED_PIPE_STATUS);
        }
        default_hook(info);
    }));
}

/// Recognizes the panic message of `print!` and `println!` for a closed pipe: error
/// 32 on Unix, 109 or 232 on Windows.
fn is_failed_print(message: &str) -> bool {
    message.starts_with("failed printing to stdout")
        && ["(os error 32)", "(os error 109)", "(os error 232)"]
            .iter()
            .any(|code| message.ends_with(code))
}

#[cfg(test)]
mod tests {
    use super::is_failed_print;

    #[test]
    fn only_a_closed_pipe_ends_quietly() {
        assert!(is_failed_print(
            "failed printing to stdout: Broken pipe (os error 32)"
        ));
        assert!(is_failed_print(
            "failed printing to stdout: The pipe is being closed. (os error 232)"
        ));
        assert!(!is_failed_print(
            "failed printing to stdout: No space left on device (os error 28)"
        ));
        assert!(!is_failed_print("index out of bounds"));
    }
}
