use marsal_a_spion::bot::{BotConfig, run};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    if args.len() == 1 && matches!(args[0].as_str(), "--help" | "-h") {
        println!(
            "Usage: mas-bot-client <level 1-9> <server[:port]> <game name>\nCreates a game and waits for an opponent. Default port: 4000.\nLevel 1 plays randomly; level 9 uses the strongest local strategy.\nExample: mas-bot-client 7 localhost \"Bot battle\""
        );
        return ExitCode::SUCCESS;
    }
    match BotConfig::parse(args).and_then(run) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("{message}");
            ExitCode::FAILURE
        }
    }
}
