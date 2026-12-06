use rand::Rng;

/// Generate slug acak (min..=max karakter) dari charset custom.
pub fn generate(charset: &[u8], min: usize, max: usize) -> String {
    let mut rng = rand::thread_rng();
    let len = rng.gen_range(min..=max);
    (0..len).map(|_| charset[rng.gen_range(0..charset.len())] as char).collect()
}

/// Validasi nama file `{slug}.{ext}` untuk route proxy (anti path traversal).
pub fn parse_file<'a>(file: &'a str, charset: &[u8], min: usize, max: usize) -> Option<(&'a str, &'a str)> {
    let (slug, ext) = file.rsplit_once('.')?;
    let slug_ok = (min..=max).contains(&slug.len()) && slug.bytes().all(|b| charset.contains(&b));
    let ext_ok = (1..=5).contains(&ext.len()) && ext.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    (slug_ok && ext_ok).then_some((slug, ext))
}
