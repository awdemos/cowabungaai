//! Outbound URL SSRF validation and bounded text fetching helpers.

use std::net::IpAddr;
use std::time::Duration;

pub fn is_forbidden_ip(ip: &IpAddr, allow_private: bool) -> bool {
    if let IpAddr::V6(v6) = ip {
        if let Some(v4) = v6.to_ipv4_mapped() {
            return is_forbidden_ip(&IpAddr::V4(v4), allow_private);
        }
    }
    match ip {
        IpAddr::V4(v4) => {
            if v4.is_unspecified()
                || v4.is_broadcast()
                || v4.octets()[0] == 0
                || v4.is_link_local()
                || v4.is_multicast()
            {
                return true;
            }
            if v4.octets() == [100, 100, 100, 200] {
                return true;
            }
            if !allow_private
                && (v4.is_private()
                    || v4.is_loopback()
                    || (v4.octets()[0] == 100 && (64..=127).contains(&v4.octets()[1]))
                    || v4.octets()[0] == 192 && v4.octets()[1] == 0 && v4.octets()[2] == 0)
            {
                return true;
            }
            false
        }
        IpAddr::V6(v6) => {
            let seg = v6.segments();
            if v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_multicast()
                || (seg[0] & 0xffc0) == 0xfe80
            {
                return true;
            }
            if !allow_private && (v6.is_unique_local() || seg[0] == 0x2001 && seg[1] == 0x0db8) {
                return true;
            }
            false
        }
    }
}

pub async fn validate_outbound_url(raw: &str, allow_private: bool) -> Result<reqwest::Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 {
        return Err("URL must be 1..2048 characters".to_string());
    }
    let url = reqwest::Url::parse(trimmed).map_err(|_| "Invalid URL".to_string())?;
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err("URL scheme must be http or https".to_string());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("URL must not embed credentials".to_string());
    }
    let host = url
        .host_str()
        .ok_or_else(|| "URL must include a host".to_string())?;
    let host_lower = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    if host_lower == "localhost"
        || host_lower.ends_with(".localhost")
        || host_lower.starts_with("metadata.")
        || host_lower == "metadata"
    {
        if !(allow_private && (host_lower == "localhost" || host_lower.ends_with(".localhost"))) {
            return Err("Host is not permitted for outbound requests".to_string());
        }
    }
    let port = url.port_or_known_default().unwrap_or(80);
    if let Ok(ip) = host_lower.parse::<IpAddr>() {
        if is_forbidden_ip(&ip, allow_private) {
            return Err("Resolved IP address is not permitted".to_string());
        }
        return Ok(url);
    }
    let lookup = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::lookup_host((host_lower.as_str(), port)),
    )
    .await
    .map_err(|_| "DNS resolution timed out".to_string())?
    .map_err(|e| format!("DNS resolution failed: {e}"))?;
    let mut found = 0usize;
    for addr in lookup {
        found += 1;
        if is_forbidden_ip(&addr.ip(), allow_private) {
            return Err("Host resolves to a disallowed IP range".to_string());
        }
    }
    if found == 0 {
        return Err("Host did not resolve to any IP address".to_string());
    }
    Ok(url)
}

pub async fn fetch_text_bounded(
    raw_url: &str,
    allow_private: bool,
    max_bytes: usize,
    timeout: Duration,
) -> Result<(u16, String), String> {
    let url = validate_outbound_url(raw_url, allow_private).await?;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(4))
        .timeout(timeout)
        .build()
        .map_err(|_| "Failed to build HTTP client".to_string())?;
    let mut resp = client
        .get(url)
        .header("User-Agent", "CowabungaAI-WebSearch/1.0")
        .send()
        .await
        .map_err(|e| e.without_url().to_string())?;
    let status = resp.status().as_u16();
    let mut buf: Vec<u8> = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| e.without_url().to_string())?
    {
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            break;
        }
        buf.extend_from_slice(&chunk);
    }
    Ok((status, String::from_utf8_lossy(&buf).into_owned()))
}

pub fn html_to_text(html: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut i = 0usize;
    let bytes = html.as_bytes();
    let lower = html.to_ascii_lowercase();
    while i < bytes.len() && out.chars().count() < max_chars {
        if lower[i..].starts_with("<script")
            || lower[i..].starts_with("<style")
            || lower[i..].starts_with("<noscript")
        {
            let tag = if lower[i..].starts_with("<script") {
                "script"
            } else if lower[i..].starts_with("<style") {
                "style"
            } else {
                "noscript"
            };
            let close = format!("</{tag}>");
            if let Some(pos) = lower[i..].find(&close) {
                i += pos + close.len();
                continue;
            } else {
                break;
            }
        }
        if bytes[i] == b'<' {
            if let Some(end) = html[i..].find('>') {
                i += end + 1;
                out.push(' ');
                continue;
            } else {
                break;
            }
        }
        let ch = html[i..].chars().next().unwrap_or(' ');
        out.push(ch);
        i += ch.len_utf8();
    }
    let mut decoded = out
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'");
    let mut result = String::with_capacity(decoded.len());
    let mut last_ws = false;
    for c in decoded.drain(..) {
        if c.is_whitespace() {
            if !last_ws {
                result.push(' ');
            }
            last_ws = true;
        } else {
            result.push(c);
            last_ws = false;
        }
    }
    result.trim().chars().take(max_chars).collect()
}
