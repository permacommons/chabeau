use chabeau::utils::text::without_control_codes;
use chabeau::{cli, core};

fn main() {
    if let Err(err) = cli::main() {
        if let Some(config_err) = err.downcast_ref::<core::config::io::ConfigError>() {
            eprintln!("❌ Failed to load configuration: {config_err}");
        } else {
            let err = without_control_codes(&err.to_string());
            eprintln!("Error: {err}");
        }
        std::process::exit(1);
    }
}
