fn main() {
    if let Err(e) = ccost::run() {
        eprintln!("error: {e:#}");
        std::process::exit(1);
    }
}
