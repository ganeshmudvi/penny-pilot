//! Minimal S3-compatible object storage client (path-style, AWS Signature V4) for RustFS, MinIO, SeaweedFS, Garage or AWS S3.
//! Used for receipts when RECEIPTS_STORAGE=s3. No SDK: four small calls signed with the HMAC and SHA-256 crates we already have.

use chrono::Utc;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

#[derive(Clone)]
pub struct S3 {
    endpoint: String,
    host: String,
    region: String,
    bucket: String,
    access: String,
    secret: String,
}

fn env(k: &str) -> Option<String> {
    std::env::var(k)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// Some(client) only when RECEIPTS_STORAGE=s3 and the S3_* settings are present.
pub fn from_env() -> Result<Option<S3>, String> {
    if env("RECEIPTS_STORAGE").as_deref() != Some("s3") {
        return Ok(None);
    }
    let need = |k: &str| env(k).ok_or(format!("RECEIPTS_STORAGE=s3 needs {k}"));
    let endpoint = need("S3_ENDPOINT")?.trim_end_matches('/').to_string();
    let host = endpoint.split("//").nth(1).unwrap_or(&endpoint).to_string();
    Ok(Some(S3 {
        host,
        endpoint,
        region: env("S3_REGION").unwrap_or_else(|| "us-east-1".into()),
        bucket: env("S3_BUCKET").unwrap_or_else(|| "fin-receipts".into()),
        access: need("S3_ACCESS_KEY")?,
        secret: need("S3_SECRET_KEY")?,
    }))
}

fn hmac(key: &[u8], data: &str) -> Vec<u8> {
    let mut m = Hmac::<Sha256>::new_from_slice(key).expect("any key length");
    m.update(data.as_bytes());
    m.finalize().into_bytes().to_vec()
}

impl S3 {
    async fn call(
        &self,
        http: &reqwest::Client,
        method: reqwest::Method,
        key: Option<&str>,
        body: Vec<u8>,
    ) -> Result<reqwest::Response, String> {
        let path = match key {
            Some(k) => format!("/{}/{k}", self.bucket),
            None => format!("/{}", self.bucket),
        };
        let now = Utc::now();
        let (date, stamp) = (
            now.format("%Y%m%d").to_string(),
            now.format("%Y%m%dT%H%M%SZ").to_string(),
        );
        let payload = hex::encode(Sha256::digest(&body));
        let canonical = format!(
            "{}\n{path}\n\nhost:{}\nx-amz-content-sha256:{payload}\nx-amz-date:{stamp}\n\nhost;x-amz-content-sha256;x-amz-date\n{payload}",
            method.as_str(),
            self.host
        );
        let scope = format!("{date}/{}/s3/aws4_request", self.region);
        let to_sign = format!(
            "AWS4-HMAC-SHA256\n{stamp}\n{scope}\n{}",
            hex::encode(Sha256::digest(canonical.as_bytes()))
        );
        let k = hmac(format!("AWS4{}", self.secret).as_bytes(), &date);
        let k = hmac(&k, &self.region);
        let k = hmac(&k, "s3");
        let k = hmac(&k, "aws4_request");
        let sig = hex::encode(hmac(&k, &to_sign));
        let auth = format!(
            "AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders=host;x-amz-content-sha256;x-amz-date, Signature={sig}",
            self.access
        );
        let req = http
            .request(method, format!("{}{path}", self.endpoint))
            .header("x-amz-date", stamp)
            .header("x-amz-content-sha256", payload)
            .header("Authorization", auth)
            .timeout(std::time::Duration::from_secs(30))
            .body(body);
        crate::breaker::send("receipt storage", req)
            .await
            .map_err(|e| format!("storage unreachable: {e}"))
    }

    /// Creates the bucket if it isn't there yet.
    pub async fn ensure_bucket(&self, http: &reqwest::Client) -> Result<(), String> {
        let r = self.call(http, reqwest::Method::PUT, None, vec![]).await?;
        let s = r.status();
        if s.is_success() || s == reqwest::StatusCode::CONFLICT {
            Ok(())
        } else {
            Err(format!("couldn't create bucket {}: {s}", self.bucket))
        }
    }

    pub async fn put(
        &self,
        http: &reqwest::Client,
        key: &str,
        data: Vec<u8>,
    ) -> Result<(), String> {
        let r = self
            .call(http, reqwest::Method::PUT, Some(key), data)
            .await?;
        if r.status().is_success() {
            Ok(())
        } else {
            Err(format!("storage refused the upload: {}", r.status()))
        }
    }

    pub async fn get(&self, http: &reqwest::Client, key: &str) -> Result<Vec<u8>, String> {
        let r = self
            .call(http, reqwest::Method::GET, Some(key), vec![])
            .await?;
        if !r.status().is_success() {
            return Err(format!("storage couldn't find the file: {}", r.status()));
        }
        r.bytes()
            .await
            .map(|b| b.to_vec())
            .map_err(|e| e.to_string())
    }

    pub async fn delete(&self, http: &reqwest::Client, key: &str) -> Result<(), String> {
        let r = self
            .call(http, reqwest::Method::DELETE, Some(key), vec![])
            .await?;
        if r.status().is_success() || r.status() == reqwest::StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(format!("storage refused the delete: {}", r.status()))
        }
    }
}
