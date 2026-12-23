fn main() {
    std::process::exit(siv_extractor_sdk::run_named(
        "siv-extract-scip",
        env!("CARGO_PKG_VERSION"),
        siv_extract_scip::extract,
    ));
}
