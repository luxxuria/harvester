use anyhow::{Context as _, Result};
use reqwest::{Client, Proxy};
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, pem::PemObject as _},
};
use std::{
    env, fs,
    sync::{Arc, LazyLock},
    time::Duration,
};

pub const MAX_FUTURES: usize = 480;
pub const MAX_TCP_WORKERS: usize = 300;
pub const MAX_PING_WORKERS: usize = 150;
pub const MAX_SPEED_WORKERS: usize = 5;

pub const HARVEST_INTERVAL: Duration = Duration::from_hours(1);
pub const TCP_CHECK_TIMEOUT: Duration = Duration::from_secs(3);
pub const IP_CHECK_TIMEOUT: Duration = Duration::from_secs(5);
pub const SPEED_CHECK_TIMEOUT: Duration = Duration::from_secs(9);

pub const IP_CHECK_URLS: &[&str] = &["https://api.ipify.org", "https://icanhazip.com"];

pub const SPEED_TEST_URLS: &[&str] = &[
    "https://ash-speed.hetzner.com/100MB.bin",
    "https://speedtest.ipvolume.net/100MB.bin",
    "https://hkg.download.datapacket.com/100mb.bin",
    "https://devlab.itlibra.com/files/pdf/pdf-100mb.pdf",
    "http://sgp.download.datapacket.com/100mb.bin",
    "https://speed.cloudflare.com/__down?bytes=80000000",
];

pub const NODES_PATH: &str = "core/nodes.txt";
pub const ASN_DB_PATH: &str = "core/GeoLite2-ASN.mmdb";
pub const COUNTRY_DB_PATH: &str = "core/GeoLite2-Country.mmdb";

pub const PING_RESULT_PATH: &str = "assets/ping_tested.txt";
pub const SPEED_RESULT_PATH: &str = "assets/speed_tested.txt";
pub const NON_RU_PATH: &str = "assets/non_ru.txt";

pub static CLIENT: LazyLock<Client> = LazyLock::new(|| {
    const TIMEOUT: Duration = Duration::from_secs(20);
    const CONNECT_TIMEOUT: Duration = Duration::from_secs(7);

    let init = || -> Result<Client, reqwest::Error> {
        let mut builder = Client::builder()
            .timeout(TIMEOUT)
            .connect_timeout(CONNECT_TIMEOUT);
        if let Ok(proxy_scheme) = env::var("PROXY_SCHEME") {
            let proxy_scheme = proxy_scheme.trim();
            if !proxy_scheme.is_empty() {
                builder = builder.proxy(Proxy::all(proxy_scheme)?);
            }
        }

        builder.build()
    };

    match init() {
        Ok(client) => client,
        Err(err) => {
            eprintln!("failed to initialize HTTP client: {err}");
            std::process::exit(1);
        }
    }
});

pub static TLS_CONFIG: LazyLock<ClientConfig> = LazyLock::new(|| {
    let init = || -> Result<ClientConfig> {
        let pem = fs::read("/etc/ssl/certs/ca-certificates.crt")
            .context("failed to read /etc/ssl/certs/ca-certificates.crt")?;
        let mut roots = RootCertStore::empty();
        for cert in CertificateDer::pem_reader_iter(std::io::Cursor::new(&pem)) {
            roots
                .add(cert.context("failed to parse CA certificate")?)
                .context("failed to add CA certificate")?;
        }
        let mut config = ClientConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_protocol_versions(rustls::ALL_VERSIONS)
        .context("failed to configure TLS versions")?
        .with_root_certificates(roots)
        .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(config)
    };

    match init() {
        Ok(config) => config,
        Err(err) => {
            eprintln!("failed to load root certificates: {err:#}");
            std::process::exit(1);
        }
    }
});
