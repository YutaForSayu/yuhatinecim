mod config;
mod ratelimit;
mod slug;

use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
    time::Duration,
};

use axum::{
    body::Body,
    extract::{ConnectInfo, DefaultBodyLimit, Multipart, Path, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use axum::response::Html;

use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use serde::Serialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use config::Config;
use ratelimit::RateLimiter;

const MAX_UPLOAD: usize = 5 * 1024 * 1024; // 5 MB per gambar
const S3_SIGN_TTL: Duration = Duration::from_secs(120);
const BODY_LIMIT: usize = MAX_UPLOAD + 512 * 1024; // overhead multipart

struct AppState {
    cfg: Config,
    bucket: Bucket,
    creds: Credentials,
    http: reqwest::Client,
    limiter: RateLimiter,
}

// ---------- error ----------
struct ApiError {
    status: StatusCode,
    msg: String,
    retry_after: Option<u64>,
}

impl ApiError {
    fn new(status: StatusCode, msg: impl Into<String>) -> Self {
        Self { status, msg: msg.into(), retry_after: None }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut res = (self.status, Json(json!({ "success": false, "error": self.msg }))).into_response();
        if let Some(s) = self.retry_after {
            if let Ok(v) = HeaderValue::from_str(&s.to_string()) {
                res.headers_mut().insert(header::RETRY_AFTER, v);
            }
        }
        res
    }
}

// ---------- client IP (Cloudflare Tunnel) ----------
fn canonical(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map(IpAddr::V4).unwrap_or(IpAddr::V6(v6)),
        v4 => v4,
    }
}

/// Peer yang boleh dipercaya header-nya: cloudflared berjalan lokal / di jaringan privat.
fn is_internal(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00 || (v6.segments()[0] & 0xffc0) == 0xfe80,
    }
}

/// IPv6 dikelompokkan per /64 supaya user tidak bisa bypass dengan ganti suffix.
fn normalize(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V6(v6) => {
            let s = v6.segments();
            IpAddr::V6([s[0], s[1], s[2], s[3], 0, 0, 0, 0].into())
        }
        v4 => v4,
    }
}

fn client_ip(headers: &HeaderMap, peer: SocketAddr, trust: bool) -> IpAddr {
    let peer_ip = canonical(peer.ip());
    let mut ip = peer_ip;
    // Header CF-Connecting-IP HANYA dipercaya jika koneksi datang dari cloudflared (lokal/privat).
    // Kalau service ini terekspos langsung ke internet, header dari klien diabaikan (anti spoof).
    if trust && is_internal(peer_ip) {
        if let Some(real) = headers
            .get("cf-connecting-ip")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<IpAddr>().ok())
        {
            ip = canonical(real);
        }
    }
    normalize(ip)
}

// ---------- upload ----------
#[derive(Serialize)]
struct UploadResponse {
    success: bool,
    file_id: String,
    date: String,
    url: String,
    size: String,
    sha256: String,
}

async fn upload(
    State(st): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    mut mp: Multipart,
) -> Result<Json<UploadResponse>, ApiError> {
    // 1) Rate limit sebelum body dibaca
    let ip = client_ip(&headers, peer, st.cfg.trust_cf_header);
    if let Err(wait) = st.limiter.check(ip) {
        return Err(ApiError {
            status: StatusCode::TOO_MANY_REQUESTS,
            msg: format!("Rate limit: maksimal {} upload per {} detik. Coba lagi dalam {} detik.", st.limiter.max(), st.cfg.rate_window_secs, wait),
            retry_after: Some(wait),
        });
    }

    // 2) Ambil field `file` atau `image`, dibaca bertahap dengan batas 5 MB
    let mut data: Option<Vec<u8>> = None;
    while let Some(mut field) = mp.next_field().await.map_err(|e| ApiError::new(e.status(), e.body_text()))? {
        let name = field.name().unwrap_or("");
        if name != "file" && name != "image" {
            continue;
        }
        if let Some(ct) = field.content_type() {
            if !ct.to_ascii_lowercase().starts_with("image/") {
                return Err(ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "Hanya file image/* yang diizinkan"));
            }
        }
        let mut buf: Vec<u8> = Vec::new();
        while let Some(chunk) = field.chunk().await.map_err(|e| ApiError::new(e.status(), e.body_text()))? {
            if buf.len() + chunk.len() > MAX_UPLOAD {
                return Err(ApiError::new(StatusCode::PAYLOAD_TOO_LARGE, "Ukuran gambar maksimal 5 MB"));
            }
            buf.extend_from_slice(&chunk);
        }
        data = Some(buf);
        break;
    }
    let data = data.ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "Field `file` atau `image` tidak ditemukan"))?;
    if data.is_empty() {
        return Err(ApiError::new(StatusCode::BAD_REQUEST, "File kosong"));
    }

    // 3) Validasi sebenarnya lewat magic bytes (Content-Type dari klien bisa dipalsukan)
    let kind = infer::get(&data)
        .filter(|k| k.mime_type().starts_with("image/"))
        .ok_or_else(|| ApiError::new(StatusCode::UNSUPPORTED_MEDIA_TYPE, "File bukan gambar yang valid (image/*)"))?;
    let (mime, ext) = (kind.mime_type(), kind.extension());

    let sha256 = hex::encode(Sha256::digest(&data));

    // 4) Generate slug unik & simpan ke S3
    let mut stored: Option<String> = None;
    for _ in 0..8 {
        let slug = slug::generate(&st.cfg.slug_charset, st.cfg.slug_min, st.cfg.slug_max);
        let key = format!("{}{}.{}", st.cfg.s3_prefix, slug, ext);

        // cek apakah key sudah ada (HEAD via presigned URL)
        let head_url = st.bucket.head_object(Some(&st.creds), &key).sign(S3_SIGN_TTL);
        match st.http.head(head_url).send().await {
            Ok(r) if r.status() == StatusCode::NOT_FOUND => {}
            Ok(r) if r.status().is_success() => continue, // slug sudah dipakai
            Ok(r) => {
                tracing::error!("S3 HEAD status {}", r.status());
                return Err(ApiError::new(StatusCode::BAD_GATEWAY, "Storage error"));
            }
            Err(e) => {
                tracing::error!("S3 HEAD: {e}");
                return Err(ApiError::new(StatusCode::BAD_GATEWAY, "Storage error"));
            }
        }

        // upload (PUT via presigned URL)
        let mut put = st.bucket.put_object(Some(&st.creds), &key);
        put.headers_mut().insert("content-type", mime);
        let put_url = put.sign(S3_SIGN_TTL);
        match st.http.put(put_url).header(header::CONTENT_TYPE, mime).body(data.clone()).send().await {
            Ok(r) if r.status().is_success() => {
                stored = Some(slug);
                break;
            }
            Ok(r) => {
                tracing::error!("S3 PUT status {}", r.status());
                return Err(ApiError::new(StatusCode::BAD_GATEWAY, "Gagal menyimpan ke storage"));
            }
            Err(e) => {
                tracing::error!("S3 PUT: {e}");
                return Err(ApiError::new(StatusCode::BAD_GATEWAY, "Gagal menyimpan ke storage"));
            }
        }
    }
    let slug = stored.ok_or_else(|| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, "Gagal membuat slug unik"))?;

    tracing::info!(%ip, %slug, size = data.len(), "uploaded");

    Ok(Json(UploadResponse {
        success: true,
        url: format!("{}/{}.{}", st.cfg.public_url, slug, ext),
        file_id: slug,
        date: chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
        size: format!("{:.2} kb", data.len() as f64 / 1024.0),
        sha256,
    }))
}

// ---------- proxy raw image: /{slug}.{ext} ----------
fn mime_from_ext(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "tif" | "tiff" => "image/tiff",
        "avif" => "image/avif",
        "heic" => "image/heic",
        "heif" => "image/heif",
        "jxr" => "image/vnd.ms-photo",
        "psd" => "image/vnd.adobe.photoshop",
        _ => return None,
    })
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({ "success": false, "error": "Not found" }))).into_response()
}

async fn serve_file(State(st): State<Arc<AppState>>, Path(file): Path<String>, headers: HeaderMap) -> Response {
    let Some((_, ext)) = slug::parse_file(&file, &st.cfg.slug_charset, st.cfg.slug_min, st.cfg.slug_max) else {
        return not_found();
    };

    let url = format!("{}/{}{}", st.cfg.s3_public_base, st.cfg.s3_prefix, file);
    let mut req = st.http.get(&url);
    for h in [header::RANGE, header::IF_NONE_MATCH, header::IF_MODIFIED_SINCE] {
        if let Some(v) = headers.get(&h) {
            req = req.header(h, v);
        }
    }

    let up = match req.send().await {
        Ok(r) => r,
        Err(e) => {
            tracing::error!("upstream error: {e}");
            return (StatusCode::BAD_GATEWAY, Json(json!({ "success": false, "error": "Storage unreachable" }))).into_response();
        }
    };

    let status = up.status();
    if status == StatusCode::NOT_FOUND || status == StatusCode::FORBIDDEN {
        return not_found();
    }
    if !(status.is_success() || status == StatusCode::NOT_MODIFIED) {
        return (StatusCode::BAD_GATEWAY, Json(json!({ "success": false, "error": "Storage error" }))).into_response();
    }

    let mut out = HeaderMap::new();
    for h in [
        header::CONTENT_LENGTH,
        header::CONTENT_RANGE,
        header::ACCEPT_RANGES,
        header::ETAG,
        header::LAST_MODIFIED,
    ] {
        if let Some(v) = up.headers().get(&h) {
            out.insert(h, v.clone());
        }
    }
    let ctype = mime_from_ext(ext)
        .map(HeaderValue::from_static)
        .or_else(|| up.headers().get(header::CONTENT_TYPE).cloned())
        .unwrap_or_else(|| HeaderValue::from_static("application/octet-stream"));
    out.insert(header::CONTENT_TYPE, ctype);
    out.insert(header::CACHE_CONTROL, HeaderValue::from_static("public, max-age=31536000, immutable"));
    out.insert(HeaderName::from_static("x-content-type-options"), HeaderValue::from_static("nosniff"));
    out.insert(header::CONTENT_SECURITY_POLICY, HeaderValue::from_static("default-src 'none'; sandbox"));
    out.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    out.insert(HeaderName::from_static("cross-origin-resource-policy"), HeaderValue::from_static("cross-origin"));

    let mut res = Response::new(Body::from_stream(up.bytes_stream()));
    *res.status_mut() = status;
    *res.headers_mut() = out;
    res
}

async fn index() -> Html<&'static str> {
    Html(include_str!("../static/index.html"))
}

async fn health() -> &'static str {
    "ok"
}

#[tokio::main]
async fn main() {
    let _ = dotenvy::dotenv();
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "yhcdn=info".into()))
        .init();

    let cfg = Config::from_env().unwrap_or_else(|e| {
        eprintln!("Config error: {e}");
        std::process::exit(1);
    });

    let endpoint: url::Url = cfg.s3_endpoint.parse().expect("S3_ENDPOINT bukan URL valid");
    let style = if cfg.s3_path_style { UrlStyle::Path } else { UrlStyle::VirtualHost };
    let bucket = Bucket::new(endpoint, style, cfg.s3_bucket.clone(), cfg.s3_region.clone()).expect("S3 bucket");
    let creds = Credentials::new(cfg.s3_access_key.clone(), cfg.s3_secret_key.clone());

    let limiter = RateLimiter::new(cfg.rate_max, Duration::from_secs(cfg.rate_window_secs));
    let addr = cfg.bind_addr;
    let state = Arc::new(AppState {
        cfg,
        bucket,
        creds,
        http: reqwest::Client::builder().connect_timeout(Duration::from_secs(5)).build().expect("http client"),
        limiter,
    });

    // GC rate limiter tiap menit
    {
        let st = state.clone();
        tokio::spawn(async move {
            let mut t = tokio::time::interval(Duration::from_secs(60));
            loop {
                t.tick().await;
                st.limiter.gc();
            }
        });
    }

    let app = Router::new()
        .route("/", get(index))
        .route("/health", get(health))
        .route("/upload", post(upload).layer(DefaultBodyLimit::max(BODY_LIMIT)))
        .route("/:file", get(serve_file))
        .fallback(|| async { not_found() })
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(addr).await.expect("bind");
    tracing::info!("YhCDN listening on {addr}");
    axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await
        .unwrap();
}
