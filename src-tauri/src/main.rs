// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use clap::Parser;
use handy_app_lib::CliArgs;

fn main() {
    let cli_args = CliArgs::parse();
    if let Some(model) = &cli_args.local_worker {
        std::process::exit(handy_app_lib::run_local_worker(model, cli_args.cpu_only));
    }
    handy_app_lib::run(cli_args)
}
