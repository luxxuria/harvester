use anyhow::Result;
use chrono::Local;
use crossterm::terminal;
use dashmap::DashSet;
use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use hickory_resolver::TokioResolver;
use nohash_hasher::BuildNoHashHasher;
use reqwest::Response;
use std::{
    borrow::Cow,
    cmp::Reverse,
    fmt::Write as _,
    io::{self, Write as _},
    sync::Arc,
    time::Duration,
};
use tokio::{
    fs::read_to_string, io::AsyncBufReadExt as _, sync::Semaphore, task::JoinSet, time::sleep,
};
use tokio_util::io::StreamReader;
use url::Url;
use uuid::Uuid;
use xxhash_rust::xxh3::Xxh3;

use crate::{
    config::CLIENT,
    line_store::{LineReader, LineStore},
    types::{NohashDashSet, ParsedLine, SourceContent, UriFingerprint, UrlStats, VlessNode},
    utils::{build_resolver, resolve_host},
};

const ALLOWED_SECURITY: &[&str] = &["reality", "tls"];
const ALLOWED_NETWORKS: &[&str] = &["raw", "tcp", "xhttp", "ws", "grpc"];

const TASK_SLEEP: Duration = Duration::from_secs(2);
const MAX_TASKS: usize = 30;
const MAX_ATTEMPTS: u8 = 2;
const MAX_DNS_FUTURES: usize = 300;

pub async fn fetch_nodes(nodes_file: &str) -> Result<LineReader> {
    let content = read_to_string(nodes_file).await?;
    let sources: Vec<&str> = content.lines().map(str::trim).collect();
    let resolver = build_resolver();
    let dns_semaphore = Arc::new(Semaphore::new(MAX_DNS_FUTURES));

    let mut store = LineStore::new();
    let mut stats: Vec<UrlStats<'_>> = Vec::new();

    let uri_fp_set: NohashDashSet = DashSet::with_hasher(BuildNoHashHasher::default());

    let mut stream = stream::iter(sources)
        .map(|src| {
            let resolver = resolver.clone();
            let semaphore = Arc::clone(&dns_semaphore);
            async { process_source(src, &uri_fp_set, resolver, semaphore).await }
        })
        .buffer_unordered(MAX_TASKS)
        .filter_map(std::future::ready);

    while let Some((src_url, src_content)) = stream.next().await {
        let SourceContent {
            vless_nodes,
            parsed_lines,
            resolved_lines,
        } = src_content;

        for node in vless_nodes {
            store.push_node(node);
        }

        stats.push(UrlStats {
            src_url,
            parsed_lines,
            resolved_lines,
        });
    }

    print_harvest_stats(stats);

    Ok(store.into_reader())
}

async fn process_source<'a>(
    src: &'a str,
    uri_fp: &NohashDashSet,
    resolver: TokioResolver,
    semaphore: Arc<Semaphore>,
) -> Option<(&'a str, SourceContent)> {
    for attempt in 0..MAX_ATTEMPTS {
        if attempt > 0 {
            sleep(TASK_SLEEP).await;
        }
        let response = match CLIENT.get(src).send().await {
            Ok(resp) => resp,
            Err(err) if err.is_connect() => continue,
            _ => break,
        };

        if response.status().is_success() {
            let content = process_link_response(response, uri_fp, resolver, semaphore).await;
            return Some((src, content));
        }
        break;
    }
    None
}

async fn process_link_response(
    response: Response,
    uri_fp: &NohashDashSet,
    resolver: TokioResolver,
    semaphore: Arc<Semaphore>,
) -> SourceContent {
    let stream = response.bytes_stream().map_err(io::Error::other);
    let mut reader = StreamReader::new(stream);

    let mut vless_nodes: Vec<VlessNode> = Vec::new();
    let mut resolved_set: JoinSet<Result<VlessNode>> = JoinSet::new();
    let mut parsed_lines: u32 = 0;
    let mut resolved_lines: u32 = 0;

    let mut line = String::with_capacity(8 * 1024);

    loop {
        line.clear();
        let Ok(bytes) = reader.read_line(&mut line).await else {
            break;
        };
        if bytes == 0 {
            break;
        }

        let Some(ParsedLine {
            normalized_uri,
            host,
            port,
        }) = check_line(&line, uri_fp)
        else {
            continue;
        };
        parsed_lines += 1;

        #[expect(clippy::expect_used)]
        let permit = Arc::clone(&semaphore)
            .acquire_owned()
            .await
            .expect("dns_semaphore closed");

        let resolver = resolver.clone();

        let _unused = resolved_set.spawn(async move {
            let _permit = permit;
            let host_ip = resolve_host(&host, &resolver).await?;
            Ok(VlessNode {
                url: normalized_uri,
                host_ip,
                port,
            })
        });

        while let Some(res) = resolved_set.try_join_next() {
            if let Ok(Ok(node)) = res {
                resolved_lines += 1;
                vless_nodes.push(node);
            }
        }
    }

    while let Some(res) = resolved_set.join_next().await {
        if let Ok(Ok(node)) = res {
            resolved_lines += 1;
            vless_nodes.push(node);
        }
    }

    SourceContent {
        vless_nodes,
        parsed_lines,
        resolved_lines,
    }
}

fn check_line(line: &str, uri_fp: &NohashDashSet) -> Option<ParsedLine> {
    let parsed = parse_vless_uri(line)?;
    let UriFingerprint {
        uuid,
        uuid_bytes,
        host,
        port,
    } = extract_uri_fp(&parsed)?;

    let is_reality = is_uri_valid(&parsed)?;

    let fp_hash = get_fp_hash(uuid_bytes, host, port);
    if !uri_fp.insert(fp_hash) {
        return None;
    }

    let normalized_uri = normalize_params(&parsed, uuid, host, port, is_reality);
    Some(ParsedLine {
        normalized_uri,
        host: host.to_owned(),
        port,
    })
}

fn is_uri_valid(uri: &Url) -> Option<bool> {
    let mut is_reality = false;
    let mut have_security = false;
    let mut has_sni = false;
    let mut has_pbk = false;

    for (k, v) in uri.query_pairs() {
        if v.is_empty() {
            continue;
        }

        let key = k.as_ref();
        let val = v.as_ref();

        match key {
            "security" => {
                if !ALLOWED_SECURITY.contains(&val) {
                    return None;
                }
                have_security = true;
                is_reality = val == "reality";
            }
            "type" => {
                if !ALLOWED_NETWORKS.contains(&val) {
                    return None;
                }
            }
            "pbk" => {
                has_pbk = true;
            }
            "sni" | "host" => {
                has_sni = true;
            }
            _ => (),
        }
    }

    let valid = have_security && (!is_reality || (has_pbk && has_sni));

    valid.then_some(is_reality)
}

fn normalize_params(uri: &Url, uuid: &str, host: &str, port: u16, is_reality: bool) -> String {
    let mut res = String::with_capacity(uri.as_str().len() + 16);
    let _written = write!(res, "vless://{uuid}@{host}:{port}");
    let start = res.len();
    res.push('?');

    {
        let mut serializer = url::form_urlencoded::Serializer::for_suffix(&mut res, start + 1);
        for (k, v) in uri.query_pairs() {
            let key = k.as_ref();
            if is_ignored_param(key) || (key == "pbk" && !is_reality) {
                continue;
            }
            let val = if key == "type" && v == "tcp" {
                "raw"
            } else {
                v.as_ref()
            };
            if key == "fp" && val == "unsafe" {
                continue;
            }
            let _appended = serializer.append_pair(key, val);
        }
    }

    if res.len() == start + 1 {
        let _popped = res.pop();
    }
    if let Some(c) = uri.fragment().filter(|c| !c.is_empty()) {
        res.push('#');
        res.push_str(c);
    }
    res
}

fn parse_vless_uri(line: &str) -> Option<Url> {
    let trimmed = line.trim();
    trimmed.starts_with("vless://").then_some(())?;

    let uri = if trimmed.contains("&amp;") {
        Cow::Owned(trimmed.replace("&amp;", "&"))
    } else {
        Cow::Borrowed(trimmed)
    };

    Url::parse(&uri).ok()
}

fn extract_uri_fp(parsed: &Url) -> Option<UriFingerprint<'_>> {
    let uuid = parsed.username();
    let uuid_bytes = Uuid::parse_str(uuid).ok()?;

    let host = parsed.host_str().filter(|h| !h.is_empty())?;
    let port = parsed.port().filter(|&p| p != 0)?;

    Some(UriFingerprint {
        uuid,
        uuid_bytes,
        host,
        port,
    })
}

fn get_fp_hash(uuid: Uuid, host: &str, port: u16) -> u64 {
    let mut hasher = Xxh3::new();
    hasher.update(uuid.as_bytes());
    hasher.update(host.as_bytes());
    hasher.update(&port.to_le_bytes());
    hasher.digest()
}

const fn is_ignored_param(k: &str) -> bool {
    k.eq_ignore_ascii_case("insecure")
        || k.eq_ignore_ascii_case("allowinsecure")
        || k.eq_ignore_ascii_case("skipcertverify")
        || k.eq_ignore_ascii_case("extra")
        || k.eq_ignore_ascii_case("scmaxeachpostbytes")
        || k.eq_ignore_ascii_case("scminpostsintervalms")
        || k.eq_ignore_ascii_case("scmaxconcurrentposts")
        || k.eq_ignore_ascii_case("xpaddingbytes")
        || k.eq_ignore_ascii_case("nogrpcheader")
        || k.eq_ignore_ascii_case("headertype")
        || k.eq_ignore_ascii_case("encryption")
}

#[expect(clippy::shadow_unrelated)]
fn print_harvest_stats(mut stats: Vec<UrlStats<'_>>) {
    const NUMERIC_COLS_WIDTH: usize = 20;
    const SAFETY_MARGIN: usize = 1;

    let term_width = terminal::size().map_or(80, |(w, _)| usize::from(w));

    let max_url_len = term_width
        .saturating_sub(NUMERIC_COLS_WIDTH + SAFETY_MARGIN)
        .max(20);

    let all_parsed_lines: u32 = stats.iter().map(|s| s.parsed_lines).sum();
    let all_resolved_lines: u32 = stats.iter().map(|s| s.resolved_lines).sum();

    stats.sort_unstable_by_key(|item| Reverse(item.resolved_lines));

    let table_width = max_url_len + NUMERIC_COLS_WIDTH;
    let separator = "-".repeat(table_width);

    let stdout = io::stdout();
    let mut handle = stdout.lock();

    let _unused = writeln!(
        handle,
        "[{}] Sources stats:",
        Local::now().format("%H:%M:%S")
    );
    let _unused = writeln!(
        handle,
        "{:<width$} | {:<6} | {:<6}",
        "Source",
        "Parsed",
        "Resolved",
        width = max_url_len
    );
    let _unused = writeln!(handle, "{separator}");

    for UrlStats {
        src_url,
        parsed_lines,
        resolved_lines,
    } in &stats
    {
        let truncated_url = truncate_url_left(src_url, max_url_len);
        let _unused = writeln!(
            handle,
            "{truncated_url:<max_url_len$} | {parsed_lines:<6} | {resolved_lines:<6}"
        );
    }

    let _unused = writeln!(handle, "{separator}");
    let _unused = writeln!(
        handle,
        "Parsed lines: {all_parsed_lines}, resolved nodes: {all_resolved_lines}."
    );
}

fn truncate_url_left(url: &str, max_len: usize) -> Cow<'_, str> {
    let char_count = url.chars().count();

    if char_count <= max_len {
        return Cow::Borrowed(url);
    }

    if max_len <= 3 {
        return Cow::Borrowed("...");
    }

    let n = char_count - (max_len - 3);
    let tail: String = url.chars().skip(n).collect();
    Cow::Owned(format!("...{tail}"))
}
