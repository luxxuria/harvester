use crate::TestResult;
use crate::config::{
    ASN_DB_PATH, COUNTRY_DB_PATH, NON_RU_PATH, PING_RESULT_PATH, SPEED_RESULT_PATH,
};
use crate::types::NodeOutput;
use anyhow::{Result, bail};
use chrono::Local;
use maxminddb::{self, Reader, path};
use std::io;
use std::net::IpAddr;
use tokio::fs::File;
use tokio::io::{AsyncWriteExt as _, BufWriter};

struct ProcessedNode<'a> {
    pub url: String,
    pub speed: u64,
    pub iso_code: &'a str,
    pub hoster: String,
}

pub async fn finalize_and_save(results: Vec<NodeOutput>) -> Result<()> {
    if results.is_empty() {
        bail!("results is empty");
    }

    if let Err(err) = save_ping_results(&results).await {
        eprintln!("failed to save ping tested: {err:?}");
    }

    let asn_reader = Reader::open_readfile(ASN_DB_PATH)?;
    let country_reader = Reader::open_readfile(COUNTRY_DB_PATH)?;

    let mut speed_entries: Vec<ProcessedNode<'_>> = results
        .iter()
        .filter_map(|node| match &node.result {
            TestResult::Speed { speed, ip } => {
                let speed = *speed;
                let (url, iso_code, hoster) =
                    process_speed_node(&node.url, speed, *ip, &country_reader, &asn_reader);
                Some(ProcessedNode {
                    url,
                    speed,
                    iso_code,
                    hoster,
                })
            }
            TestResult::Ping => None,
        })
        .collect();

    speed_entries.sort_unstable_by_key(|a| std::cmp::Reverse(a.speed));

    save_speed_lists(&speed_entries).await?;

    println!(
        "[{}] Total: {}, speed: {}",
        Local::now().format("%H:%M:%S"),
        results.len(),
        speed_entries.len()
    );

    Ok(())
}

pub async fn save_ping_results(urls: &[NodeOutput]) -> Result<()> {
    let file = File::create(PING_RESULT_PATH).await?;
    let mut writer = BufWriter::new(file);

    for node in urls {
        writer.write_all(node.url.as_bytes()).await?;
        writer.write_all(b"\n").await?;
    }
    writer.flush().await?;

    println!("[{}] Ping results saved", Local::now().format("%H:%M:%S"));

    Ok(())
}

async fn save_speed_lists(entries: &[ProcessedNode<'_>]) -> io::Result<()> {
    {
        let file = File::create(SPEED_RESULT_PATH).await?;
        let mut writer = BufWriter::new(file);
        for entry in entries {
            writer.write_all(entry.url.as_bytes()).await?;
            writer.write_all(b"\n").await?;
        }
        writer.flush().await?;
    }

    {
        let file = File::create(NON_RU_PATH).await?;
        let mut writer = BufWriter::new(file);
        for entry in entries
            .iter()
            .filter(|e| e.iso_code != "RU" && e.hoster != "Cloudflare")
        {
            writer.write_all(entry.url.as_bytes()).await?;
            writer.write_all(b"\n").await?;
        }
        writer.flush().await?;
    }

    println!("[{}] Speed results saved", Local::now().format("%H:%M:%S"));

    Ok(())
}

pub fn process_speed_node<'a>(
    raw_url: &str,
    speed: u64,
    ip: IpAddr,
    country_reader: &'a Reader<Vec<u8>>,
    asn_reader: &Reader<Vec<u8>>,
) -> (String, &'a str, String) {
    let (base_url, fragment) = raw_url.split_once('#').unwrap_or((raw_url, ""));

    let country_iso = country_reader
        .lookup(ip)
        .ok()
        .and_then(|res| res.decode_path::<&str>(&path!["country", "iso_code"]).ok())
        .flatten();

    let server_hoster = asn_reader
        .lookup(ip)
        .ok()
        .and_then(|res| {
            res.decode_path::<&str>(&path!["autonomous_system_organization"])
                .ok()
        })
        .flatten()
        .map(clean_provider_name)
        .filter(|s| !s.is_empty());

    let hoster_unwraped = server_hoster.clone().unwrap_or_default();

    let (iso_code, hoster_name, flag) =
        if let (Some(iso), Some(hoster)) = (country_iso, server_hoster) {
            (iso, Some(hoster), get_flag_emoji(iso))
        } else {
            let decoded = urlencoding::decode(fragment).unwrap_or_default();
            let trimmed = decoded.trim();

            let hoster = if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.chars().take(30).collect::<String>())
            };
            ("XX", hoster, "🌐".to_string())
        };

    #[expect(clippy::option_if_let_else)]
    let formatted = match hoster_name {
        Some(hoster) => format!("{base_url}#{flag}{speed}Mb | {hoster}"),
        None => format!("{base_url}#{flag}{speed}Mb"),
    };

    (formatted, iso_code, hoster_unwraped)
}

fn clean_provider_name(raw_name: &str) -> String {
    let junk_symbols = ['.', ','];
    let junk_words = [
        "LLC",
        "Inc",
        "Ltd",
        "LTD",
        "PJSC",
        "Corporation",
        "BV",
        "BV-01",
        "SA",
        "GmbH",
        "UAB",
    ];

    raw_name
        .split_whitespace()
        .map(|w| w.replace(junk_symbols, ""))
        .filter(|w| !w.is_empty() && !junk_words.contains(&w.as_str()))
        .collect::<Vec<String>>()
        .join(" ")
}

fn get_flag_emoji(code: &str) -> String {
    code.chars()
        .filter_map(|c| {
            let upper = c.to_ascii_uppercase();
            u32::from(upper)
                .checked_add(0x1F1A5)
                .and_then(char::from_u32)
        })
        .collect()
}
