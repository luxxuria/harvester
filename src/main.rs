use anyhow::{Context as _, Result};
use chrono::Local;
use futures_util::{StreamExt as _, stream};
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::{env, sync::atomic::AtomicUsize};
use tokio::sync::Semaphore;
use tokio::time::{Instant, sleep};

mod config;
mod config_builder;
mod finalizer;
mod stages;
mod utils;
mod vless_collector;

use crate::config::MAX_FUTURES;
use crate::{
    config::{
        MAX_PING_WORKERS, MAX_SPEED_WORKERS, MAX_TCP_WORKERS, NodeOutput, TestResult,
    },
    stages::test_proxy,
};
use config::NODES_PATH;

#[tokio::main]
async fn main() -> Result<()> {
    let exe_path = env::current_exe()?;
    let exe_dir = exe_path.parent().context("Cant find binary path")?;
    env::set_current_dir(exe_dir)?;

    utils::check_environment()?;
    utils::wait_for_network().await;

    println!(
        "[{}] Environment ready. Running scheduler",
        Local::now().format("%H:%M:%S")
    );

    run_scheduler().await?;

    Ok(())
}

async fn run_scheduler() -> Result<()> {
    loop {
        println!(
            "[{}] Updating GeoLite databases",
            Local::now().format("%H:%M:%S")
        );

        if let Some(time_to_harvest) = utils::time_until_stale() {
            println!(
                "[{}] Data file is up to date. Next harvest in {}h {}m.",
                Local::now().format("%H:%M:%S"),
                time_to_harvest.as_secs() / 3600,
                (time_to_harvest.as_secs() % 3600) / 60
            );
            sleep(time_to_harvest).await;
        }
        utils::update_geolite_db().await?;

        let start = Instant::now();

        println!("[{}] Starting harvest...", Local::now().format("%H:%M:%S"));
        let result = run_full_harvest().await;

        let duration = start.elapsed();

        match result {
            Ok(()) => {
                println!(
                    "[{}] Update completed. Duration: {duration:.2?}",
                    Local::now().format("%H:%M:%S")
                );
            }
            Err(err) => {
                eprintln!(
                    "[{}] Update failed after {duration:.2?}: {err:#}",
                    Local::now().format("%H:%M:%S")
                );
                sleep(Duration::from_secs(300)).await;
            }
        }
    }
}

async fn run_full_harvest() -> Result<()> {
    let raw_urls = vless_collector::fetch_nodes(NODES_PATH).await?;
    let processed = AtomicUsize::new(0);

    let tcp_semaphore = Semaphore::new(MAX_TCP_WORKERS);
    let ping_semaphore = Semaphore::new(MAX_PING_WORKERS);
    let speed_semaphore = Semaphore::new(MAX_SPEED_WORKERS);

    let results: Vec<NodeOutput> = stream::iter(raw_urls)
        .map(async |vless_node| {
            let result = test_proxy(
                &vless_node,
                &tcp_semaphore,
                &ping_semaphore,
                &speed_semaphore,
            )
            .await;

            let count = processed.fetch_add(1, Ordering::Relaxed) + 1;
            if count.is_multiple_of(5000) {
                println!("[{}] processed: {count}", Local::now().format("%H:%M:%S"));
            }

            let Ok(result) = result else {
                return None;
            };
            Some(NodeOutput {
                url: vless_node.url,
                result,
            })
        })
        .buffer_unordered(MAX_FUTURES)
        .filter_map(std::future::ready)
        .collect()
        .await;

    println!(
        "[{}] Harvest completed. Valid results: {}",
        Local::now().format("%H:%M:%S"),
        results.len()
    );

    finalizer::finalize_and_save(results).await?;

    Ok(())
}
