//! Read Retry-After on an initial document without issuing a second store request.
use crate::notify::retry_ms;
use serde_json::Value;
use std::time::Duration;
use thirtyfour::WebDriver;

// Chrome's navigation timing API exposes the status but not the headers. Only on
// a denial, read the temporary driver's events locally. Never log the raw response
// (including via thirtyfour's debug tracing), follow redirects or use a proxy.
pub(super) async fn retry_delay(driver: &WebDriver, url: &str, status: u64) -> Option<i64> {
    let mut endpoint = driver.server_url().clone();
    if endpoint.host_str() != Some("127.0.0.1") {
        return None;
    }
    endpoint.set_path(&format!("/session/{}/se/log", driver.session_id()));
    let response = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(2))
        .build()
        .ok()?
        .post(endpoint)
        .header("Content-Type", "application/json")
        .body(r#"{"type":"performance"}"#)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .bytes()
        .await
        .ok()?;
    let body: Value = serde_json::from_slice(&response).ok()?;
    body["value"]
        .as_array()?
        .iter()
        .filter_map(|entry| {
            let event: Value = serde_json::from_str(entry["message"].as_str()?).ok()?;
            delay(&event["message"], url, status)
        })
        .max()
}

fn delay(event: &Value, url: &str, status: u64) -> Option<i64> {
    let params = &event["params"];
    let response = &params["response"];
    if event["method"] != "Network.responseReceived"
        || params["type"] != "Document"
        || response["url"] != url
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
    fn only_the_blocked_document_can_extend_the_wait() {
        let url = "http://127.0.0.1/fixture/products/1";
        let mut event = json!({
            "method": "Network.responseReceived",
            "params": {"type":"Document","response":{
                "status":429,"url":url,"headers":{"ReTrY-AfTeR":" 5400 "}
            }}
        });
        assert_eq!(delay(&event, url, 429), Some(5_400_000));
        assert_eq!(delay(&event, "http://127.0.0.1/other", 429), None);
        assert_eq!(delay(&event, url, 403), None);
        event["params"]["type"] = json!("Fetch");
        assert_eq!(delay(&event, url, 429), None);
        event["params"]["type"] = json!("Document");
        for raw in ["", "nan", "1e9", "1.5", "-1", "Inf", "invalid"] {
            event["params"]["response"]["headers"]["ReTrY-AfTeR"] = json!(raw);
            assert_eq!(delay(&event, url, 429), None);
        }
    }
}
