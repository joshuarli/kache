#[cfg(unix)]
fn main() {
    std::process::exit(kache_e2e::cc_bench_cli::main(std::env::args_os().collect()));
}

