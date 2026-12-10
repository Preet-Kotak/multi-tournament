use anyhow::{Context, Result};
use reqwest::multipart;
use sha1::{Digest, Sha1};
use tracing::warn;

use crate::config::Config;

const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024; // 8 MB safety bound for Render 512 MB RAM

/// Download an attachment (e.g., from Discord CDN) into memory up to `MAX_IMAGE_BYTES`.
pub async fn download_image_bytes(http: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    let resp = http
        .get(url)
        .timeout(std::time::Duration::from_secs(20))
        .send()
        .await
        .context("Failed to download image")?;

    if !resp.status().is_success() {
        anyhow::bail!("Image download returned HTTP {}", resp.status());
    }

    if let Some(len) = resp.content_length()
        && len as usize > MAX_IMAGE_BYTES
    {
        anyhow::bail!("Image exceeds 8 MB limit");
    }

    let bytes = resp.bytes().await?;
    if bytes.len() > MAX_IMAGE_BYTES {
        anyhow::bail!("Image exceeds 8 MB limit");
    }
    Ok(bytes.to_vec())
}

/// Detect `(mime_type, extension)` from raw image magic bytes, falling back to filename extension.
pub fn detect_image_mime_and_ext(
    bytes: &[u8],
    fallback_filename: &str,
) -> (&'static str, &'static str) {
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]) {
        return ("image/png", "png");
    }
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return ("image/jpeg", "jpg");
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return ("image/webp", "webp");
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return ("image/gif", "gif");
    }
    let lower = fallback_filename.to_lowercase();
    if lower.ends_with(".jpg") || lower.ends_with(".jpeg") {
        ("image/jpeg", "jpg")
    } else if lower.ends_with(".webp") {
        ("image/webp", "webp")
    } else if lower.ends_with(".gif") {
        ("image/gif", "gif")
    } else {
        ("image/png", "png")
    }
}

/// Upload raw image bytes directly to Cloudinary using signed REST upload (no heavy SDK needed).
pub async fn upload_bytes_to_cloudinary(
    http: &reqwest::Client,
    config: &Config,
    bytes: Vec<u8>,
    filename: &str,
    public_id: &str,
    folder: &str,
) -> Option<String> {
    let (cloud_name, api_key, api_secret) = config.cloudinary_creds()?;

    let (mime_str, ext) = detect_image_mime_and_ext(&bytes, filename);
    let upload_name = if filename.contains('.') {
        filename.to_string()
    } else {
        format!("{filename}.{ext}")
    };

    let timestamp = chrono::Utc::now().timestamp().to_string();
    // Cloudinary signature: alphabetical params joined by '&' + api_secret, SHA-1 hex
    let to_sign = format!(
        "folder={folder}&overwrite=true&public_id={public_id}&timestamp={timestamp}{api_secret}"
    );
    let mut hasher = Sha1::new();
    hasher.update(to_sign.as_bytes());
    let signature = hex::encode(hasher.finalize());

    let part = match multipart::Part::bytes(bytes)
        .file_name(upload_name)
        .mime_str(mime_str)
    {
        Ok(p) => p,
        Err(e) => {
            warn!(error = %e, "Failed building Cloudinary multipart");
            return None;
        }
    };

    let form = multipart::Form::new()
        .text("api_key", api_key.to_string())
        .text("timestamp", timestamp)
        .text("public_id", public_id.to_string())
        .text("folder", folder.to_string())
        .text("overwrite", "true")
        .text("signature", signature)
        .part("file", part);

    let endpoint = format!("https://api.cloudinary.com/v1_1/{cloud_name}/image/upload");
    match http
        .post(&endpoint)
        .multipart(form)
        .timeout(std::time::Duration::from_secs(30))
        .send()
        .await
    {
        Ok(resp) if resp.status().is_success() => {
            let body: serde_json::Value = resp.json().await.ok()?;
            body.get("secure_url")
                .and_then(|v| v.as_str())
                .map(str::to_string)
        }
        Ok(resp) => {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            warn!(%status, %text, "Cloudinary upload failed");
            None
        }
        Err(e) => {
            warn!(error = %e, "Cloudinary HTTP request error");
            None
        }
    }
}
