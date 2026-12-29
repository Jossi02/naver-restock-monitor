//! Inspect the temporary driver's local events. Never issue a second store request.
use crate::notify::retry_ms;
use crate::options::{self, Snapshot};
use serde_json::{Value, json};
use std::time::Duration;
use thirtyfour::WebDriver;

// Never log raw Chrome events (including via WebDriver tracing), forward
// browser data, follow redirects or use a proxy for the driver connection.
async fn local(driver: &WebDriver, command: &str, args: Value) -> Option<Value> {
    let mut endpoint = driver.server_url().clone();
    if endpoint.host_str() != Some("127.0.0.1") {
        return None;
    }
    endpoint.set_path(&format!("/session/{}/{command}", driver.session_id()));
    let mut response = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(5))
        .build()
        .ok()?
        .post(endpoint)
        .json(&args)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?;
    let mut bytes = Vec::new();
    while let Some(part) = response.chunk().await.ok()? {
        if bytes.len() + part.len() > 32 * 1024 * 1024 {
            return None;
        }
        bytes.extend_from_slice(&part);
    }
    serde_json::from_slice(&bytes).ok()
}

async fn events(driver: &WebDriver) -> Option<Value> {
    local(driver, "se/log", json!({"type":"performance"})).await
}

pub(super) async fn discard(driver: &WebDriver) {
    let _ = events(driver).await;
}

pub(super) async fn retry_delay(
    driver: &WebDriver,
    url: &str,
    status: u64,
    document: bool,
) -> Option<i64> {
    let body = events(driver).await?;
    body["value"]
        .as_array()?
        .iter()
        .filter_map(|entry| {
            let event: Value = serde_json::from_str(entry["message"].as_str()?).ok()?;
            delay(&event["message"], url, status, document)
        })
        .max()
}

// Require a matching top-level navigation and product response from the same
// loader. Never use a previous page, another channel or recommendation data.
pub(super) async fn product(
    driver: &WebDriver,
    page: &str,
    product_url: &str,
    id: &str,
) -> Option<Snapshot> {
    let log = events(driver).await?;
    let request = request_id(&log, page, product_url)?;
    let body = local(
        driver,
        "goog/cdp/execute",
        json!({
            "cmd":"Network.getResponseBody","params":{"requestId":request}
        }),
    )
    .await?;
    let result = &body["value"];
    if result["base64Encoded"] != false {
        return None;
    }
    let payload: Value = serde_json::from_str(result["body"].as_str()?).ok()?;
    options::parse(&payload, id)
}

fn request_id(log: &Value, page: &str, product_url: &str) -> Option<String> {
    let mut loader = None;
    let mut request = None;
    for entry in log["value"].as_array()? {
        let event: Value = serde_json::from_str(entry["message"].as_str()?).ok()?;
        let message = &event["message"];
        if message["method"] != "Network.responseReceived" {
            continue;
        }
        let params = &message["params"];
        let response = &params["response"];
        let url = response["url"].as_str()?.split('?').next()?;
        if params["type"] == "Document" && url == page {
            if response["status"] != 200 {
                return None;
            }
            loader = Some(params["loaderId"].as_str()?.to_owned());
            request = None;
        } else if url == product_url
            && loader.is_some()
            && params["loaderId"].as_str() == loader.as_deref()
        {
            if response["status"] != 200
                || response["fromDiskCache"] == true
                || response["fromServiceWorker"] == true
                || !matches!(params["type"].as_str(), Some("Fetch" | "XHR"))
                || request.is_some()
            {
                return None;
            }
            request = Some(params["requestId"].as_str()?.to_owned());
        }
    }
    request
}

fn delay(event: &Value, url: &str, status: u64, document: bool) -> Option<i64> {
    let params = &event["params"];
    let response = &params["response"];
    if event["method"] != "Network.responseReceived"
        || if document {
            params["type"] != "Document"
        } else {
            !matches!(params["type"].as_str(), Some("Fetch" | "XHR"))
        }
        || response["url"].as_str()?.split('?').next()? != url
        || response["status"] != status
    {
        return None;
    }
    let (_, value) = response["headers"]
        .as_object()?
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("retry-after"))?;
    let raw = value.as_str()?.trim();
    // HTTP delay-seconds is a decimal integer, not a floating-point infinity.
    if raw.bytes().all(|b| b.is_ascii_digit()) || httpdate::parse_http_date(raw).is_ok() {
        retry_ms(raw)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn current_document_and_unambiguous_response_only() {
        let page = "https://example.invalid/demo/products/123";
        let endpoint = "https://example.invalid/n/v2/channels/A/products/123";
        let event = |kind: &str, url: &str, loader: &str, cached: bool| {
            json!({"message":json!({"message":{
            "method":"Network.responseReceived","params":{"loaderId":loader,"requestId":"123.4",
            "type":kind,"response":{"url":url,"status":200,"fromDiskCache":cached}}
        }}).to_string()})
        };
        let doc = event("Document", page, "current", false);
        let good = event(
            "Fetch",
            &format!("{endpoint}?public=true"),
            "current",
            false,
        );
        let inspect = |items: Value| request_id(&json!({"value":items}), page, endpoint);
        assert_eq!(inspect(json!([doc, good])).as_deref(), Some("123.4"));
        for invalid in [
            json!([good]),
            json!([doc, good, good]),
            json!([doc, good, doc]),
            json!([doc, event("XHR", endpoint, "other", false)]),
            json!([doc, event("Fetch", endpoint, "current", true)]),
            json!([
                doc,
                event("Fetch", &format!("{endpoint}4"), "current", false)
            ]),
            json!([
                doc,
                event(
                    "XHR",
                    "https://other.invalid/n/v2/channels/A/products/123",
                    "current",
                    false
                )
            ]),
        ] {
            assert!(inspect(invalid).is_none());
        }
    }

    #[test]
    fn only_the_blocked_document_can_extend_the_wait() {
        let url = "http://127.0.0.1/fixture/products/1";
        let mut event = json!({
            "method": "Network.responseReceived",
            "params": {"type":"Document","response":{
                "status":429,"url":url,"headers":{"ReTrY-AfTeR":" 5400 "}
            }}
        });
        assert_eq!(delay(&event, url, 429, true), Some(5_400_000));
        assert_eq!(delay(&event, "http://127.0.0.1/other", 429, true), None);
        assert_eq!(delay(&event, url, 403, true), None);
        event["params"]["type"] = json!("Fetch");
        assert_eq!(delay(&event, url, 429, true), None);
        event["params"]["response"]["url"] = json!(format!("{url}?example=1"));
        assert_eq!(delay(&event, url, 429, false), Some(5_400_000));
        event["params"]["type"] = json!("Document");
        for raw in ["", "nan", "1e9", "1.5", "-1", "Inf", "invalid"] {
            event["params"]["response"]["headers"]["ReTrY-AfTeR"] = json!(raw);
            assert_eq!(delay(&event, url, 429, true), None);
        }
    }
}
