fn main() {
    std::process::exit(siv_extractor_sdk::run_named(
        "siv-extract-sql",
        env!("CARGO_PKG_VERSION"),
        siv_extract_sql::extract,
    ));
}
