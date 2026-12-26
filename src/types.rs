use std::{
    net::IpAddr,
    sync::atomic::{AtomicUsize, Ordering},
};

use dashmap::DashSet;
use nohash_hasher::BuildNoHashHasher;
use uuid::Uuid;

pub struct NodeOutput {
    pub url: String,
    pub result: TestResult,
}

pub enum TestResult {
    Ping,
    Speed { speed: u64, ip: IpAddr },
}

pub struct VlessNode {
    pub url: String,
    pub host_ip: IpAddr,
    pub port: u16,
}

pub type NohashDashSet = DashSet<u64, BuildNoHashHasher<u64>>;

pub struct SourceContent {
    pub vless_nodes: Vec<VlessNode>,
    pub parsed_lines: u32,
    pub resolved_lines: u32,
}

pub struct UrlStats<'a> {
    pub src_url: &'a str,
    pub parsed_lines: u32,
    pub resolved_lines: u32,
}

pub struct ParsedLine {
    pub normalized_uri: String,
    pub host: String,
    pub port: u16,
}
pub struct UriFingerprint<'a> {
    pub uuid: &'a str,
    pub uuid_bytes: Uuid,
    pub host: &'a str,
    pub port: u16,
}

#[derive(Debug)]
pub enum TestError {
    TcpTimeout,
    TcpError,
    ConfigParse,
    CoreCreate,
    CoreStart,
    GetIpTimeout,
    GetIpError(IpFetchError),
}

#[derive(Debug)]
pub enum IpFetchError {
    Request,
    InvalidIp,
}

#[derive(Default)]
pub struct ErrorStats {
    tcp_timeout: AtomicUsize,
    tcp_error: AtomicUsize,
    config_parse: AtomicUsize,
    core_create: AtomicUsize,
    core_start: AtomicUsize,
    get_ip_timeout: AtomicUsize,
    get_ip_request: AtomicUsize,
    get_ip_invalid: AtomicUsize,
}

impl ErrorStats {
    pub fn record(&self, err: &TestError) {
        let counter = match err {
            TestError::TcpTimeout => &self.tcp_timeout,
            TestError::TcpError => &self.tcp_error,
            TestError::ConfigParse => &self.config_parse,
            TestError::CoreCreate => &self.core_create,
            TestError::CoreStart => &self.core_start,
            TestError::GetIpTimeout => &self.get_ip_timeout,
            TestError::GetIpError(IpFetchError::Request) => &self.get_ip_request,
            TestError::GetIpError(IpFetchError::InvalidIp) => &self.get_ip_invalid,
        };
        let _unused = counter.fetch_add(1, Ordering::Relaxed);
    }

    pub fn print_summary(&self) {
        println!(
            "Failed steps:\n  \
             TCP timeout:     {}\n  \
             TCP error:       {}\n  \
             Config parse:    {}\n  \
             Core create:     {}\n  \
             Core start:      {}\n  \
             GetIP timeout:   {}\n  \
             GetIP request:   {}\n  \
             GetIP invalid:   {}",
            self.tcp_timeout.load(Ordering::Relaxed),
            self.tcp_error.load(Ordering::Relaxed),
            self.config_parse.load(Ordering::Relaxed),
            self.core_create.load(Ordering::Relaxed),
            self.core_start.load(Ordering::Relaxed),
            self.get_ip_timeout.load(Ordering::Relaxed),
            self.get_ip_request.load(Ordering::Relaxed),
            self.get_ip_invalid.load(Ordering::Relaxed),
        );
    }
}
