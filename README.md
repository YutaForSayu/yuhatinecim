# YhCDN

Image CDN API — Rust + Axum. Upload ke S3-compatible object storage, akses lewat proxy `/{slug}.{ext}`.

## Fitur
- `POST /upload` (multipart, field `file` atau `image`), maks **5 MB** per gambar
- Hanya `image/*` — divalidasi lewat **magic bytes**, bukan cuma header Content-Type
- Slug acak 5–10 karakter dari charset custom (`SLUG_CHARSET`)
- Proxy raw image `GET /{slug}.{ext}` (streaming, Range, ETag, cache 1 tahun)
- Rate limit **25 upload / 5 menit per IP** (sliding window, in-memory)
- Storage via presigned request (`rusty-s3` + rustls, tanpa OpenSSL)

## Jalankan
```bash
cp .env.example .env   # isi kredensial S3
cargo run --release
```

```bash
curl -F "file=@foto.png" http://127.0.0.1:3000/upload
curl -F "image=@foto.png" http://127.0.0.1:3000/upload
```

## Rate limit per IP di belakang Cloudflare Tunnel
cloudflared meneruskan IP asli pengunjung lewat header `CF-Connecting-IP`.
YhCDN memakai header itu **hanya jika koneksi berasal dari localhost / jaringan privat**
(yaitu cloudflared). Jika ada yang mengakses service langsung dari luar, header diabaikan
sehingga tidak bisa di-spoof.

Yang perlu kamu lakukan:
1. Bind ke `127.0.0.1:3000` (default) dan arahkan tunnel ke `http://127.0.0.1:3000`.
   Jika pakai Docker: set `BIND_ADDR=0.0.0.0:3000`, **jangan** publish port ke host, taruh
   cloudflared & YhCDN di network Docker yang sama.
2. IPv6 dikelompokkan per `/64` supaya tidak bisa bypass dengan ganti suffix alamat.
3. Limit dipasang sebelum body dibaca, jadi upload yang kena limit tidak memakan bandwidth.

> Catatan: rate limit disimpan di memori, reset saat restart & tidak dibagi antar instance.

## Respons
```json
{
  "success": true,
  "file_id": "aZ3kq",
  "date": "2026-07-29T10:00:00.000Z",
  "url": "https://cdn.yuhatine.cyou/aZ3kq.png",
  "size": "245.50 kb",
  "sha256": "<64 hex>"
}
```
Error: `{"success": false, "error": "..."}` — 400 / 413 / 415 / 429 (+ `Retry-After`) / 502.

## Catatan
- SVG sengaja **tidak** diizinkan (bisa berisi script / XSS).
- Respons proxy memakai `X-Content-Type-Options: nosniff` + CSP `sandbox`.
