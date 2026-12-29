//! A complete page observation. Never infer a sale from a missing or malformed option.
use crate::state::Stock;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

// Keep the label as well as the store's ID so a reused ID cannot change the subscription.
pub type AlertSelection = BTreeMap<String, String>;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Variant {
    pub id: String,
    pub label: String,
    pub available: bool,
}

#[derive(Debug, PartialEq)]
pub struct Snapshot {
    pub stock: Stock,
    pub variants: Vec<Variant>,
}

impl From<Stock> for Snapshot {
    fn from(stock: Stock) -> Self {
        Self {
            stock,
            variants: vec![],
        }
    }
}

fn number(value: &Value) -> Option<String> {
    if let Some(n) = value.as_u64() {
        return Some(n.to_string());
    }
    let s = value.as_str()?;
    (!s.is_empty() && s.len() <= 32 && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.to_owned())
}

pub(crate) fn product_stock(soldout: &Value, status: &Value) -> Stock {
    match (soldout.as_bool(), status.as_str()) {
        (Some(true), Some("OUTOFSTOCK")) => Stock::Out,
        (Some(false), Some("SALE")) => Stock::In,
        _ => Stock::Unknown,
    }
}

pub(crate) fn parse(payload: &Value, expected_id: &str) -> Option<Snapshot> {
    if number(&payload["id"])? != expected_id {
        return None;
    }
    let stock = product_stock(&payload["soldout"], &payload["productStatusType"]);
    if stock == Stock::Unknown {
        return None;
    }
    let entries = match &payload["optionCombinations"] {
        Value::Array(list) => Some(list),
        Value::Null => None,
        _ => return None,
    };
    if entries.is_none_or(Vec::is_empty) {
        return (payload["optionUsable"] == false
            && (payload["options"].is_null()
                || payload["options"].as_array().is_some_and(Vec::is_empty)))
        .then(|| stock.into());
    }
    if !payload["optionUsable"].is_null() && payload["optionUsable"] != true {
        return None;
    }
    let mut seen = HashSet::new();
    let mut variants = vec![];
    for v in entries? {
        let id = number(&v["id"])?;
        if !seen.insert(id.clone()) {
            return None;
        }
        let mut names = vec![];
        for key in ["optionName1", "optionName2", "optionName3"] {
            if v[key].is_null() {
                continue;
            }
            let s = v[key].as_str()?.trim();
            if s.is_empty() {
                continue;
            }
            if s.chars().count() > 128 || s.chars().any(char::is_control) {
                return None;
            }
            names.push(s);
        }
        if names.is_empty() || !v["optionName4"].is_null() {
            return None;
        }
        let usable = match &v["usable"] {
            Value::Null => true,
            Value::Bool(b) => *b,
            _ => return None,
        };
        let available = v["stockQuantity"].as_u64()? > 0 && usable;
        if available && stock == Stock::Out {
            return None;
        }
        variants.push(Variant {
            id,
            label: names.join(" / "),
            available,
        });
    }
    Some(Snapshot { stock, variants })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_complete_options_for_the_right_product() {
        let data = json!({"id":"123", "productStatusType":"SALE","soldout":false,
        "optionCombinations":[
            {"id":10001,"optionName1":"검정","optionName2":"220","stockQuantity":0},
            {"id":"10002","optionName1":"흰색","optionName2":"250","stockQuantity":1}
        ]});
        let parsed = parse(&data, "123").unwrap();
        assert_eq!(parsed.variants.len(), 2);
        assert!(!parsed.variants[0].available);
        assert!(parsed.variants[1].available);
        assert_eq!(parsed.variants[1].label, "흰색 / 250");
        assert!(parse(&data, "456").is_none());
        for (field, bad) in [
            ("id", json!("10001")),
            ("id", json!("#3")),
            ("stockQuantity", json!(-1)),
            ("stockQuantity", json!(null)),
            ("stockQuantity", json!("2")),
            ("usable", json!("false")),
            ("optionName2", json!(false)),
        ] {
            let mut d = data.clone();
            d["optionCombinations"][1][field] = bad;
            assert!(parse(&d, "123").is_none());
        }
        for status in ["SUSPENSION", "OUTOFSTOCK", "HIDDEN"] {
            let mut d = data.clone();
            d["productStatusType"] = json!(status);
            d["soldout"] = json!(status == "OUTOFSTOCK");
            assert!(parse(&d, "123").is_none());
        }
        let mut none = data;
        none["optionCombinations"] = json!([]);
        assert!(parse(&none, "123").is_none());
        none["optionUsable"] = json!(false);
        assert_eq!(parse(&none, "123"), Some(Stock::In.into()));
    }
}
