fn main() {
    std::process::exit(siv_extractor_sdk::run_named(
        "siv-extract-k8s",
        env!("CARGO_PKG_VERSION"),
        siv_extract_k8s::extract,
    ));
}
