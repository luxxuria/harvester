use crate::config::{
    ASN_DB_PATH, CLIENT, COUNTRY_DB_PATH, HARVEST_INTERVAL, NODES_PATH,
    SPEED_RESULT_PATH,
};
use anyhow::{Context as _, Result, bail};
use hickory_resolver::{
    TokioResolver,
    config::{
        LookupIpStrategy, NameServerConfig, ResolveHosts, ResolverConfig, ResolverOpts,
        ServerOrderingStrategy,
    },
    net::runtime::TokioRuntimeProvider,
};
use std::{
    net::{IpAddr, Ipv4Addr},
    path::Path,
    time::Duration,
};
use tokio::time::{sleep, timeout};

pub fn check_environment() -> Result<()> {
    if let Err(err) = std::fs::create_dir_all("assets") {
        bail!("failed to create assets dir: {err:?}");
    }

    let mut missing = Vec::new();

    if !Path::new(NODES_PATH).exists() {
        missing.push(format!("Missing: {NODES_PATH}"));
    }

    if !missing.is_empty() {
        bail!(
            "Environment check failed. Missing files:\n  {}",
            missing.join("\n  ")
        );
    }
    Ok(())
}

pub async fn wait_for_network() {
    let test_url = "https://www.google.com/generate_204";
    println!("Waiting for network connection");
    loop {
        if let Ok(Ok(resp)) = timeout(Duration::from_secs(3), CLIENT.head(test_url).send()).await
            && resp.status().is_success()
        {
            println!("Network ready");
            break;
        }
        sleep(Duration::from_secs(3)).await;
    }
}

pub async fn update_geolite_db() -> Result<()> {
    let max_attempts: u8 = 3;
    let dbs = [
        (
            "https://github.com/P3TERX/GeoLite.mmdb/raw/download/GeoLite2-ASN.mmdb",
            ASN_DB_PATH,
        ),
        (
            "https://github.com/P3TERX/GeoLite.mmdb/raw/download/GeoLite2-Country.mmdb",
            COUNTRY_DB_PATH,
        ),
    ];

    let is_fresh = tokio::fs::metadata(ASN_DB_PATH)
        .await
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|m| m.elapsed().ok())
        .is_some_and(|elapsed| elapsed < Duration::from_hours(24));

    if is_fresh {
        println!("Databases are up to date");
        return Ok(());
    }

    for (url, path) in dbs {
        let temp_path = format!("{path}.tmp");

        for attempt in 1..=max_attempts {
            if attempt > 1 {
                sleep(Duration::from_secs(3)).await;
            }
            let update_result = async {
                let resp = CLIENT.get(url).send().await?.error_for_status()?;
                let bytes = resp.bytes().await?;
                tokio::fs::write(&temp_path, bytes).await?;
                tokio::fs::rename(&temp_path, path).await?;
                Ok::<(), anyhow::Error>(())
            }
            .await;

            if update_result.is_ok() {
                break;
            }

            if attempt == 3 {
                update_result.with_context(|| {
                    format!("Failed to update database from {url} after 3 attempts")
                })?;
            }
        }
    }
    Ok(())
}

pub fn time_until_stale() -> Option<Duration> {
    let metadata = std::fs::metadata(SPEED_RESULT_PATH).ok()?;
    let modified = metadata.modified().ok()?;
    let elapsed = modified.elapsed().ok()?;
    HARVEST_INTERVAL.checked_sub(elapsed)
}

pub fn build_resolver() -> TokioResolver {
    let mut opts = ResolverOpts::default();

    opts.timeout = Duration::from_secs(2);
    opts.attempts = 2;
    opts.ip_strategy = LookupIpStrategy::Ipv4Only;
    opts.cache_size = 4 * 1024;
    opts.use_hosts_file = ResolveHosts::Never;
    opts.num_concurrent_reqs = 2;
    opts.max_active_requests = 256;
    opts.edns0 = false;
    opts.server_ordering_strategy = ServerOrderingStrategy::RoundRobin;

    let dns_ips: [IpAddr; 4] = [
        IpAddr::V4(Ipv4Addr::new(9, 9, 9, 10)),
        IpAddr::V4(Ipv4Addr::new(64, 6, 64, 6)),
        IpAddr::V4(Ipv4Addr::new(185, 222, 222, 222)),
        IpAddr::V4(Ipv4Addr::new(149, 112, 112, 10)),
    ];

    let name_servers: Vec<NameServerConfig> = dns_ips
        .into_iter()
        .map(NameServerConfig::udp_and_tcp)
        .collect();

    let config = ResolverConfig::from_parts(None, vec![], name_servers);

    let builder = TokioResolver::builder_with_config(config, TokioRuntimeProvider::default());

    #[expect(clippy::expect_used)]
    builder
        .with_options(opts)
        .build()
        .expect("resolver creation error")
}

pub async fn resolve_host(domain: &str, resolver: &TokioResolver) -> Result<IpAddr> {
    if let Ok(ip) = domain.parse::<IpAddr>() {
        return Ok(ip);
    }

    let lookup = resolver.ipv4_lookup(domain).await;

    let lookup = match lookup {
        Ok(l) => l,
        Err(err) if err.is_nx_domain() => anyhow::bail!("NXDomain"),
        Err(err) if err.is_no_records_found() => anyhow::bail!("no ipv4 records"),
        Err(err) => return Err(err.into()),
    };

    lookup
        .answers()
        .iter()
        .find_map(|record| record.data.ip_addr())
        .context("no ipv4 resolved")
}
