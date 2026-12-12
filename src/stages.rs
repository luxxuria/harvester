use crate::{
    config::{
        IP_CHECK_TIMEOUT, SPEED_CHECK_TIMEOUT, SPEED_TEST_URLS, TCP_CHECK_TIMEOUT, TestResult,
        VlessNode
    },
    config_builder::create_config_from_url,
};
use anyhow::{Context as _, Result, bail};
use bytes::Bytes;
use chrono::Local;
use futures_util::{Stream, StreamExt as _, stream};
use percent_encoding::percent_decode_str;
use reqwest::{Client, Proxy};
use std::{
    net::{IpAddr, SocketAddr},
    time::{Duration, Instant},
};
use tokio::{
    net::TcpStream, sync::Semaphore, time::timeout,
};
use url::Url;
use xray_config::parse_xray_json;
use xray_core_rs::Core;

#[expect(clippy::expect_used)]
pub async fn test_proxy(
    vless_node: &VlessNode,
    tcp_sem: &Semaphore,
    ping_sem: &Semaphore,
    speed_sem: &Semaphore,
) -> Result<TestResult> {
    let VlessNode { url, host_ip, port } = vless_node;

    let tcp_permit = tcp_sem.acquire().await.expect("tcp_sem closed");

    tcp_check(*host_ip, *port)
        .await
        .context("tcp check error")?;
    drop(tcp_permit);

    let ping_permit = ping_sem.acquire().await.expect("ping_sem closed");

    let mut core = {
        let parsed = Url::parse(url)?;
        let json_cfg = create_config_from_url(&parsed, 0, *host_ip);
        let raw = serde_json::to_string(&json_cfg).expect("json_cfg serialize failed");
        let config = parse_xray_json(&raw)
            .map_err(|error| anyhow::anyhow!("config parse failed: {:?}", error.diagnostics))?
            .config;
        Core::new(config).context("core create failed")?
    };

    core.start().await.context("core start failed")?;
    
    let fn_res = async {
        let addr = core
            .inbound_addr(Some("socks-in"))
            .context("socks-in not bound")?;
        let proxy = Proxy::all(format!("socks5h://{addr}")).expect("wrong proxy scheme in test_proxy");

        let client = Client::builder()
            .proxy(proxy)
            .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36")
            .timeout(Duration::from_secs(10))
            .http1_only()
            .build().expect("test_proxy client build failed");

        let ip = get_server_ip(&client)
            .await
            .context("failed to get server ip")?;
        drop(ping_permit);

        let speed_permit = speed_sem.acquire().await.expect("speed_sem closed");

        let Ok(speed) = get_server_speed(&client).await else {
            return Ok(TestResult::Ping);
        };
        drop(speed_permit);

        let fragment = url.split_once('#').map_or("", |(_, fr)| fr);
        let decoded_fragment = percent_decode_str(fragment).decode_utf8_lossy();
        println!(
            "[{}] validated: {speed} mbps {decoded_fragment:.50}",
            Local::now().format("%H:%M:%S")
        );
        Ok(TestResult::Speed { speed, ip })
    }
    .await;

    let _stop_unused = core.stop().await;

    fn_res
}

async fn tcp_check(ip: IpAddr, port: u16) -> Result<()> {
    let addr = SocketAddr::new(ip, port);

    let _unused = timeout(TCP_CHECK_TIMEOUT, TcpStream::connect(addr))
        .await
        .context("timeout")??;

    Ok(())
}

async fn get_server_ip(client: &Client) -> Result<IpAddr> {
    let url1 = "https://api.ipify.org";
    let url2 = "https://ifconfig.me/ip";
    let url3 = "https://icanhazip.com";

    timeout(IP_CHECK_TIMEOUT, async {
        tokio::select! {
            Ok(res) = get_ip(client, url1) => Ok(res),
            Ok(res) = get_ip(client, url2) => Ok(res),
            Ok(res) = get_ip(client, url3) => Ok(res),
            else => bail!("all ip check services failed"),
        }
    })
    .await
    .context("timeout")?
}

async fn get_ip(client: &Client, url: &str) -> Result<IpAddr> {
    let resp = client.get(url).send().await?;
    let ip = resp.text().await.context("response error")?;
    ip.trim()
        .parse::<IpAddr>()
        .context("not a valid ip response")
}

#[expect(clippy::expect_used)]
async fn get_server_speed(client: &Client) -> Result<u64> {
    let one_server_streams: usize = 2;
    let connect_timeout = Duration::from_secs(3);
    let max_bytes: u64 = 50 * 1024 * 1024;
    let min_mbps = 48;

    let mut streams = open_speed_streams(client, one_server_streams, connect_timeout);

    let mut downloaded_bytes: u64 = 0;
    let mut start = Instant::now();

    timeout(SPEED_CHECK_TIMEOUT, async {
        let _unused = streams
            .by_ref()
            .any(|c| std::future::ready(c.is_ok()))
            .await;
        start = Instant::now();

        while downloaded_bytes < max_bytes {
            let Some(chunk) = streams.next().await else {
                break;
            };

            let Ok(chunk) = chunk else {
                continue;
            };
            
            downloaded_bytes += u64::try_from(chunk.len()).expect("chunk len exceeds u64::MAX");
        }

        Ok::<(), anyhow::Error>(())
    })
    .await
    .context("download timeout")?
    .context("download failed")?;

    let elapsed_ms = u64::try_from(start.elapsed().as_millis()).expect("elapsed_ms exceeds u64");

    if downloaded_bytes == 0 || elapsed_ms == 0 {
        bail!("empty response or elapsed time less than 1 ms");
    }

    let mbps = (downloaded_bytes) / (elapsed_ms * 125);
    if mbps < min_mbps {
        bail!("low speed: {mbps} Mbps");
    }
    Ok(mbps)
}

fn open_speed_streams(
    client: &Client,
    per_server: usize,
    connect_timeout: Duration,
) -> impl Stream<Item = reqwest::Result<Bytes>> {
    let urls: Vec<&'static str> = SPEED_TEST_URLS
        .iter()
        .copied()
        .flat_map(|url| std::iter::repeat_n(url, per_server))
        .collect();
    let total = urls.len();
    let client = client.clone();

    stream::iter(urls)
        .map(move |url| {
            let client = client.clone();
            async move {
                let resp = timeout(connect_timeout, client.get(url).send())
                    .await
                    .ok()?
                    .ok()?;
                resp.status().is_success().then(|| resp.bytes_stream())
            }
        })
        .buffer_unordered(total)
        .filter_map(std::future::ready)
        .flatten_unordered(None)
}
