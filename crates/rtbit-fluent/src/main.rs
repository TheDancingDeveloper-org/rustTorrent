#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod selftest;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|arg| arg == selftest::FLAG) {
        std::process::exit(selftest::run(&args));
    }
    rtbit_fluent::run();
}
