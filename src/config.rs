use std::{env, net::SocketAddr, str::FromStr};

pub struct Config {
    pub bind_addr: SocketAddr,
    pub public_url: String,
    pub trust_cf_header: bool,
    pub rate_max: usize,
    pub rate_window_secs: u64,
    pub slug_charset: Vec<u8>,
    pub slug_min: usize,
    pub slug_max: usize,
    pub s3_endpoint: String,
    pub s3_region: String,
    pub s3_bucket: String,
    pub s3_access_key: String,
    pub s3_secret_key: String,
    pub s3_path_style: bool,
    pub s3_prefix: String,
    pub s3_public_base: String,
}

fn req(key: &str) -> Result<String, String> {
    env::var(key)
        .map(|v| v.trim().to_string())
        .ok()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("env {key} wajib diisi"))
}

fn opt<T: FromStr>(key: &str, default: T) -> T {
    env::var(key).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default)
}

impl Config {
    pub fn from_env() -> Result<Self, String> {
        let slug_charset: Vec<u8> = env::var("SLUG_CHARSET")
            .unwrap_or_else(|_| "abcdefghijkmnpqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789".into())
            .trim()
            .bytes()
            .collect();
        if slug_charset.len() < 10 || !slug_charset.iter().all(|c| c.is_ascii_alphanumeric()) {
            return Err("SLUG_CHARSET minimal 10 karakter & hanya alfanumerik ASCII".into());
        }
        let slug_min: usize = opt("SLUG_MIN_LEN", 5);
        let slug_max: usize = opt("SLUG_MAX_LEN", 10);
        if slug_min == 0 || slug_min > slug_max {
            return Err("SLUG_MIN_LEN / SLUG_MAX_LEN tidak valid".into());
        }
        let mut prefix = env::var("S3_PREFIX").unwrap_or_default().trim().trim_start_matches('/').to_string();
        if !prefix.is_empty() && !prefix.ends_with('/') {
            prefix.push('/');
        }
        Ok(Self {
            bind_addr: opt("BIND_ADDR", "127.0.0.1:3000".parse().unwrap()),
            public_url: req("PUBLIC_URL")?.trim_end_matches('/').to_string(),
            trust_cf_header: opt("TRUST_CF_HEADER", true),
            rate_max: opt("RATE_LIMIT_MAX", 25),
            rate_window_secs: opt("RATE_LIMIT_WINDOW_SECS", 300),
            slug_charset,
            slug_min,
            slug_max,
            s3_endpoint: req("S3_ENDPOINT")?,
            s3_region: env::var("S3_REGION").unwrap_or_else(|_| "auto".into()),
            s3_bucket: req("S3_BUCKET")?,
            s3_access_key: req("S3_ACCESS_KEY")?,
            s3_secret_key: req("S3_SECRET_KEY")?,
            s3_path_style: opt("S3_PATH_STYLE", true),
            s3_prefix: prefix,
            s3_public_base: req("S3_PUBLIC_BASE")?.trim_end_matches('/').to_string(),
        })
    }
}
