//! Isolated publisher. No URLs, authentication data or live media in argv.
#[cfg(windows)]
mod camera;
mod destination;
mod feed;
mod network;
mod rtmp;
mod ts;
mod video;
mod viewer;

use anyhow::{ensure, Result};
use feed::Feed;
use screencraft_control::{StreamMode, StreamProfile};
use serde_json::json;
use std::{
    io::{self, BufRead, Read},
    sync::Arc,
    time::Duration,
};
use video::Video;

fn notify(event: serde_json::Value) {
    println!("{event}");
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [cmd] if cmd == "--publish" => {
            // Never forward third-party diagnostics, which can include a URL or stream key.
            std::panic::set_hook(Box::new(|_| {}));
            if run().is_err() {
                notify(json!({"state":"failed"}));
                std::process::exit(1);
            }
        }
        [cmd, mode, name] if cmd == "set-destination" => {
            if destination::configure(mode, name).is_err() {
                eprintln!(
                    "Check protocol, full destination URL, profile name and OS credential storage."
                );
                std::process::exit(1);
            }
            println!("Destination saved.");
        }
        _ => {
            println!("screencraft-stream set-destination <rtmps|rtmp|srt> <profile>");
            if !matches!(args.first().map(String::as_str), Some("--help" | "-h")) {
                std::process::exit(2);
            }
        }
    }
}

fn run() -> Result<()> {
    let mut line = String::new();
    io::stdin().lock().take(8192).read_line(&mut line)?;
    ensure!(line.ends_with('\n'));
    let config: StreamProfile = serde_json::from_str(&line)?;
    ensure!(config.validate().is_ok());
    let feed = Arc::new(Feed::new());
    let reader = feed.clone();
    std::thread::spawn(move || {
        let result = reader.read(io::stdin().lock(), config.max_side);
        reader.stop();
        if result.is_err() {
            notify(json!({"state":"failed"}));
        }
        // An unplugged camera or blocked DNS query must not outlive the recorder.
        std::thread::sleep(Duration::from_secs(2));
        std::process::exit(if result.is_ok() { 0 } else { 1 });
    });
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(3)
        .enable_all()
        .build()?;
    runtime.block_on(async {
        tokio::time::timeout(Duration::from_secs(8), async {
            while !feed.ready() && !feed.stopped() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await?;
        ensure!(feed.ready());
        tokio::time::sleep(Duration::from_millis(100)).await;
        match config.mode {
            StreamMode::Webrtc | StreamMode::Mjpeg => viewer::serve(&config, feed).await,
            #[cfg(windows)]
            StreamMode::VirtualCamera => camera::publish(&feed, config.fps),
            #[cfg(not(windows))]
            StreamMode::VirtualCamera => anyhow::bail!("driver unavailable"),
            _ => network::publish(&feed, &config, &destination::load(&config)?).await,
        }
    })
}
