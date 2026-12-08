use clap::Parser;
use retake::app::{self, Backends};
use retake::cli::Cli;

fn main() {
    let cli = Cli::parse();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("retake: cannot start async runtime: {e}");
            std::process::exit(app::SETUP_FAILURE);
        }
    };
    let code = runtime.block_on(app::run(cli, Backends::production));
    runtime.shutdown_background();
    std::process::exit(code);
}
