fn main() {
    let args: Vec<String> = std::env::args().collect();
    if !args.iter().any(|a| a == "--no-open") {
        std::thread::spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(600));
            liubai_downloader::open_browser();
        });
    }
    liubai_downloader::run_server();
}
