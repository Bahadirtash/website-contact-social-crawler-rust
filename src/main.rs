mod guard;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

const EVENT_NAME: &str = "website_contacts_crawled";

fn sha256_hex(b: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(b);
    h.finalize().iter().map(|x| format!("{:02x}", x)).collect()
}

pub fn clean_domain(raw: &str) -> String {
    let s = raw
        .trim()
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_start_matches("www.");
    let host = s.split('/').next().unwrap_or("").split(':').next().unwrap_or("");
    host.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == '-')
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

pub fn extract_contacts_from_corpus(domain: &str, pages_scanned: usize, corpus: &str) -> Value {
    let deobf = corpus
        .replace("&#64;", "@")
        .replace("[at]", "@")
        .replace("(at)", "@")
        .replace(" [dot] ", ".")
        .replace("(dot)", ".");

    let mut emails = Vec::new();
    for tok in deobf.split(|c: char| {
        !(c.is_ascii_alphanumeric() || c == '@' || c == '.' || c == '_' || c == '-' || c == '+')
    }) {
        if let Some(at) = tok.find('@') {
            if at >= 1 && tok.len() <= 80 && tok[at + 1..].contains('.') {
                let low = tok.trim_matches('.').to_ascii_lowercase();
                let bad = [".png", ".jpg", ".jpeg", ".svg", ".webp", ".gif", ".css", ".js", "sentry.io", "example.com", "wixpress.com"];
                if low.contains('@') && !bad.iter().any(|b| low.ends_with(b)) && !emails.contains(&low) {
                    emails.push(low);
                    if emails.len() >= 15 {
                        break;
                    }
                }
            }
        }
    }

    let low = corpus.to_ascii_lowercase();
    let mut phones = Vec::new();
    let mut rest_tel = low.as_str();
    while let Some(idx) = rest_tel.find("tel:") {
        let after = &rest_tel[idx + 4..];
        let ph: String = after
            .chars()
            .take_while(|c| c.is_ascii_digit() || *c == '+' || *c == '-' || *c == ' ')
            .filter(|c| c.is_ascii_digit() || *c == '+')
            .collect();
        if ph.len() >= 7 && ph.len() <= 18 && !phones.contains(&ph) {
            phones.push(ph);
        }
        rest_tel = after;
    }

    let find_link = |needle: &str| -> String {
        if let Some(i) = low.find(needle) {
            let tail = &low[i..];
            let seg: String = tail
                .chars()
                .take_while(|c| !c.is_whitespace() && *c != '"' && *c != '\'' && *c != '<' && *c != '>')
                .take(110)
                .collect();
            if seg.len() > needle.len() {
                return format!("https://{}", seg.trim_end_matches('/'));
            }
        }
        String::new()
    };

    let whatsapp = {
        let w1 = find_link("wa.me/");
        if !w1.is_empty() { w1 } else { find_link("api.whatsapp.com/send") }
    };
    let linkedin = {
        let l1 = find_link("linkedin.com/company/");
        if !l1.is_empty() { l1 } else { find_link("linkedin.com/in/") }
    };
    let instagram = find_link("instagram.com/");
    let facebook = find_link("facebook.com/");
    let twitter_x = {
        let x1 = find_link("x.com/");
        if !x1.is_empty() { x1 } else { find_link("twitter.com/") }
    };
    let youtube = find_link("youtube.com/");
    let tiktok = find_link("tiktok.com/@");
    let github = find_link("github.com/");

    json!({
        "domain": domain,
        "pagesScanned": pages_scanned,
        "emails": emails,
        "phones": phones,
        "whatsapp": whatsapp,
        "linkedin": linkedin,
        "instagram": instagram,
        "facebook": facebook,
        "twitterX": twitter_x,
        "youtube": youtube,
        "tiktok": tiktok,
        "github": github
    })
}

pub fn crawl_domain_contacts(raw_url: &str, crawl_subpages: bool) -> Value {
    let dom = clean_domain(raw_url);
    if dom.is_empty() || !dom.contains('.') {
        return extract_contacts_from_corpus(&dom, 0, "");
    }
    let paths: &[&str] = if crawl_subpages {
        &["", "/contact", "/about", "/impressum"]
    } else {
        &[""]
    };

    let mut corpus = String::new();
    let mut scanned = 0usize;
    for p in paths {
        let url = format!("https://{dom}{p}");
        { let body = guard::safe_curl(&url, "Mozilla/5.0 (compatible; BahaTechContactBot/1.0)", 6, false, false); if !body.is_empty() { scanned += 1; corpus.push('\n'); corpus.push_str(&body); } }
    }
    extract_contacts_from_corpus(&dom, scanned, &corpus)
}

fn charge_apify_events(count: usize) {
    if count == 0 {
        return;
    }
    let (Ok(token), Ok(run_id)) = (std::env::var("APIFY_TOKEN"), std::env::var("APIFY_ACTOR_RUN_ID")) else {
        return;
    };
    let ns = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos();
    let idem = &sha256_hex(format!("{run_id}:{ns}").as_bytes())[..32];
    let body = json!({ "eventName": EVENT_NAME, "count": count }).to_string();
    let cfg = format!(
        "header = \"Authorization: Bearer {}\"\nheader = \"idempotency-key: {idem}\"\nheader = \"Content-Type: application/json\"\n",
        token.replace('"', "")
    );
    let url = format!("https://api.apify.com/v2/actor-runs/{run_id}/charge");
    if let Ok(mut child) = Command::new("/usr/bin/curl")
        .args(["-sS", "--max-time", "8", "-X", "POST", "-K", "-", "-d", &body, &url])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
    {
        if let Some(mut sin) = child.stdin.take() {
            let _ = sin.write_all(cfg.as_bytes());
        }
        let _ = child.wait();
    }
}

fn run_batch_actor() -> bool {
    if std::env::var("APIFY_META_ORIGIN").unwrap_or_default().eq_ignore_ascii_case("STANDBY") {
        return false;
    }
    let (Ok(ds_id), Ok(kvs_id), Ok(token)) = (
        std::env::var("APIFY_DEFAULT_DATASET_ID"),
        std::env::var("APIFY_DEFAULT_KEY_VALUE_STORE_ID"),
        std::env::var("APIFY_TOKEN"),
    ) else {
        return false;
    };
    let auth = format!("header = \"Authorization: Bearer {}\"\n", token.replace('"', ""));
    let in_url = format!("https://api.apify.com/v2/key-value-stores/{kvs_id}/records/INPUT");
    let mut input_val = Value::Null;
    if let Ok(mut c) = Command::new("/usr/bin/curl")
        .args(["-sS", "--max-time", "8", "-K", "-", &in_url])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
    {
        if let Some(mut s) = c.stdin.take() {
            let _ = s.write_all(auth.as_bytes());
        }
        if let Ok(o) = c.wait_with_output() {
            input_val = serde_json::from_slice(&o.stdout).unwrap_or(Value::Null);
        }
    }

    let crawl_sub = input_val.get("crawlContactSubpages").and_then(|v| v.as_bool()).unwrap_or(true);
    let mut sites: Vec<String> = input_val
        .get("websites")
        .and_then(|a| a.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .take(200)
                .collect()
        })
        .unwrap_or_default();
    if sites.is_empty() {
        sites.push("https://omni.bahatechsoftware.com".into());
    }

    let rows: Vec<Value> = sites.iter().map(|s| crawl_domain_contacts(s, crawl_sub)).collect();
    let payload = serde_json::to_string(&rows).unwrap_or_else(|_| "[]".into());
    let ds_url = format!("https://api.apify.com/v2/datasets/{ds_id}/items");
    if let Ok(mut c) = Command::new("/usr/bin/curl")
        .args(["-sS", "--max-time", "15", "-X", "POST", "-K", "-", "-H", "Content-Type: application/json", "-d", &payload, &ds_url])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .spawn()
    {
        if let Some(mut s) = c.stdin.take() {
            let _ = s.write_all(auth.as_bytes());
        }
        let _ = c.wait();
    }
    charge_apify_events(rows.len());
    println!("✅ Crawled contacts on {} website(s) into dataset {ds_id}", rows.len());
    true
}

fn handle_http(mut stream: TcpStream) {
    let mut reader = BufReader::new(&stream);
    let mut first = String::new();
    if reader.read_line(&mut first).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = first.trim().split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("/");
    let mut content_len = 0usize;
    let mut gw_secret = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if line.to_ascii_lowercase().starts_with("x-mcpize-proxy-secret:") {
            gw_secret = line.splitn(2, ':').nth(1).unwrap_or("").trim().to_string();
        }
        if line.to_ascii_lowercase().starts_with("content-length:") {
            content_len = line.split(':').nth(1).unwrap_or("0").trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0u8; content_len.min(512 * 1024)];
    if content_len > 0 {
        let _ = reader.read_exact(&mut body);
    }

    if method == "POST" && path.starts_with("/mcp") && !guard::gateway_allows(&gw_secret) {
        let msg = "{\"error\":\"unauthorized gateway\"}";
        let _ = stream.write_all(format!("HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", msg.len(), msg).as_bytes());
        return;
    }
    let resp_json = if method == "POST" && path.starts_with("/mcp") {
        let req: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let id = req.get("id").cloned().unwrap_or(json!(1));
        match req.get("method").and_then(|m| m.as_str()).unwrap_or("") {
            "initialize" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2024-11-05",
                    "capabilities": { "tools": {} },
                    "serverInfo": { "name": "website-contact-social-crawler-rust", "version": "1.0.0" }
                }
            }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "tools": [{
                        "name": "crawl_website_contacts_socials",
                        "description": "Crawl a company website (+ /contact, /about, /impressum) for de-obfuscated emails, phone numbers, WhatsApp links, and 7 social profiles.",
                        "inputSchema": {
                            "type": "object",
                            "properties": {
                                "website": { "type": "string" }
                            },
                            "required": ["website"]
                        }
                    }]
                }
            }),
            "tools/call" => {
                let args = req.pointer("/params/arguments").cloned().unwrap_or(json!({}));
                let web = args.get("website").and_then(|s| s.as_str()).unwrap_or("https://omni.bahatechsoftware.com");
                let res = crawl_domain_contacts(web, true);
                charge_apify_events(1);
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "content": [{ "type": "text", "text": serde_json::to_string_pretty(&res).unwrap_or_default() }] }
                })
            }
            _ => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
        }
    } else {
        json!({ "status": "ok", "actor": "website-contact-social-crawler-rust", "runtime": "100% Pure Rust", "mcp": "/mcp" })
    };

    let out = serde_json::to_string(&resp_json).unwrap_or_else(|_| "{}".into());
    let http = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        out.len(),
        out
    );
    let _ = stream.write_all(http.as_bytes());
}

fn main() {
    if run_batch_actor() {
        return;
    }
    let port = std::env::var("ACTOR_WEB_SERVER_PORT")
        .or_else(|_| std::env::var("PORT"))
        .unwrap_or_else(|_| "8080".into());
    let listener = TcpListener::bind(format!("0.0.0.0:{port}")).expect("bind port");
    for s in listener.incoming().flatten() {
        handle_http(s);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deobfuscates_emails_tel_whatsapp_and_socials() {
        let html = r#"<a href="tel:+4930987654">Call</a> <p>sales[at]firma.de</p> <a href="https://wa.me/491701112233">WA</a> <a href="https://linkedin.com/company/firma-gmbh">LI</a>"#;
        let v = extract_contacts_from_corpus("firma.de", 2, html);
        assert_eq!(v["emails"][0], "sales@firma.de");
        assert_eq!(v["phones"][0], "+4930987654");
        assert_eq!(v["whatsapp"], "https://wa.me/491701112233");
        assert_eq!(v["linkedin"], "https://linkedin.com/company/firma-gmbh");
    }
}
