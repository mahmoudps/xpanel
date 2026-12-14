use std::process::ExitCode;

fn main() -> ExitCode {
    match xpanel_account_files::run_from_stdio() {
        Ok(envelope) => {
            if let Ok(json) = serde_json::to_string(&envelope) {
                println!("{json}");
            }
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::from(1)
        }
    }
}
