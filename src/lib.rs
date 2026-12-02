#[allow(warnings)]
mod bindings;

use bindings::exports::rayslash::module::provider::Guest;
use bindings::rayslash::module::{
    host,
    types::{Action, Icon, ModuleError, QueryContext, QueryResponse, ResultItem},
};
use std::{collections::BTreeMap, sync::LazyLock};

use regex_lite::{Captures, Regex};
use serde::{Deserialize, Serialize};

const RATE_CACHE_TTL_SECONDS: u64 = 6 * 60 * 60;

static MAGNITUDE_LITERAL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)((?:[0-9][0-9,]*(?:\.[0-9]*)?|\.[0-9]+)(?:e[+-]?[0-9]+)?)",
        r"(?:([kmbt])|\s*(trillions?|billions?|millions?|thousands?))\b",
    ))
    .unwrap()
});

struct Component;

// Read the per-base tables written by earlier module versions.
#[derive(Deserialize)]
struct CachedRates {
    rates: BTreeMap<String, f64>,
    #[serde(default)]
    fetched_at: u64,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
struct CachedRate {
    rate: f64,
    fetched_at: u64,
}

#[derive(Deserialize)]
struct LatestRate {
    base: String,
    quote: String,
    rate: f64,
}

impl Guest for Component {
    fn query(context: QueryContext) -> Result<QueryResponse, ModuleError> {
        let Some((amount, base, quote)) = parse(&context.query) else {
            return Ok(QueryResponse {
                results: Vec::new(),
                exclusive: false,
            });
        };
        let source_amount = format_number(amount);
        let result = if base == quote {
            Ok(amount)
        } else {
            rate(&base, &quote).and_then(|rate| {
                let value = amount * rate;
                value
                    .is_finite()
                    .then_some(value)
                    .ok_or("The converted amount is too large.")
            })
        };
        let (title, subtitle, action) = match result {
            Ok(value) => {
                let text = format!("{} {quote}", format_currency_amount(value));
                (
                    text.clone(),
                    format!(
                        "Convert {} {base} to {quote} with Frankfurter",
                        group_digits(&source_amount)
                    ),
                    Action::CopyText(text),
                )
            }
            Err(message) => {
                let subtitle = format!("{base} to {quote}. {message}");
                (
                    "Currency rate unavailable".to_owned(),
                    subtitle.clone(),
                    Action::ShowMessage(subtitle),
                )
            }
        };
        Ok(QueryResponse {
            results: vec![ResultItem {
                id: format!("currency:{source_amount}:{base}:{quote}"),
                title,
                subtitle,
                icon: Icon::PackagePath("icon.svg".into()),
                score: None,
                action,
            }],
            exclusive: true,
        })
    }
}

fn parse(input: &str) -> Option<(f64, String, String)> {
    let (head, quote) = input.trim_end().rsplit_once(char::is_whitespace)?;
    let (head, connector) = head.trim_end().rsplit_once(char::is_whitespace)?;
    let head = head.trim_end();
    let (expression, base) = head.split_at_checked(head.len().checked_sub(3)?)?;
    if !connector.eq_ignore_ascii_case("to")
        || !currency_code(base)
        || !currency_code(quote)
        || !(expression.ends_with(char::is_whitespace) || compact_amount_end(expression))
    {
        return None;
    }

    let amount = evaluate_amount(expression.trim())?;
    // Three-letter unit names also fit the currency syntax (e.g. gal to cup).
    let mut context = fend_core::Context::new();
    let unit_conversion = format!("1 {base} to {quote}").to_ascii_lowercase();
    if fend_core::evaluate(&unit_conversion, &mut context).is_ok() {
        return None;
    }
    Some((
        amount,
        base.to_ascii_uppercase(),
        quote.to_ascii_uppercase(),
    ))
}

fn currency_code(value: &str) -> bool {
    value.len() == 3 && value.bytes().all(|byte| byte.is_ascii_alphabetic())
}

fn compact_amount_end(expression: &str) -> bool {
    let mut chars = expression.chars().rev();
    match chars.next() {
        Some('0'..='9' | '.' | ')' | '%') => true,
        Some('k' | 'K' | 'm' | 'M' | 'b' | 'B' | 't' | 'T') => {
            chars.next().is_some_and(|ch| ch.is_ascii_digit())
        }
        _ => false,
    }
}

fn evaluate_amount(expression: &str) -> Option<f64> {
    if expression.is_empty() || expression.contains([';', '=']) {
        return None;
    }
    let plain = expression.replace(',', "");
    if let Ok(amount) = plain.parse::<f64>() {
        return amount.is_finite().then_some(amount);
    }

    let mut context = fend_core::Context::new();
    let expression = normalize_amount(expression);
    let result = fend_core::evaluate(
        &format!("({expression}) to unitless to 17 sf"),
        &mut context,
    )
    .ok()?;
    let text = result.get_main_result();
    let amount = text
        .strip_prefix("approx. ")
        .unwrap_or(text)
        .parse::<f64>()
        .ok()?;
    amount.is_finite().then_some(amount)
}

fn normalize_amount(expression: &str) -> String {
    let percentage;
    let expression = if let Some((left, right)) = expression.split_once('%')
        && [left, right].into_iter().all(|part| {
            let part = part.trim();
            part.replace(',', "").parse::<f64>().is_ok()
                || MAGNITUDE_LITERAL
                    .find(part)
                    .is_some_and(|matched| matched.range() == (0..part.len()))
        }) {
        percentage = format!("{left}% of {right}");
        &percentage
    } else {
        expression
    };

    let mut normalized = expression.to_owned();
    for (at, _) in expression.match_indices(['x', 'X']) {
        let left = expression[..at].trim_end();
        let right = expression[at + 1..].trim_start();
        if right.starts_with(|ch: char| matches!(ch, '0'..='9' | '.' | '('))
            && (compact_amount_end(left)
                || MAGNITUDE_LITERAL
                    .find_iter(left)
                    .last()
                    .is_some_and(|matched| matched.end() == left.len()))
        {
            normalized.replace_range(at..at + 1, "*");
        }
    }
    // Group each magnitude literal so division and powers apply to its full
    // value. Let Fend handle the arithmetic with the original decimal digits.
    MAGNITUDE_LITERAL
        .replace_all(&normalized, |captures: &Captures<'_>| {
            let matched = captures.get(0).unwrap();
            if normalized[..matched.start()]
                .ends_with(|ch: char| ch.is_alphanumeric() || matches!(ch, '_' | '.' | ','))
            {
                return matched.as_str().to_owned();
            }
            let coefficient = &captures[1];
            let suffix = captures.get(2).or_else(|| captures.get(3)).unwrap();
            let multiplier = match suffix.as_str().to_ascii_lowercase().as_str() {
                "k" | "thousand" | "thousands" => "1000",
                "m" | "million" | "millions" => "1000000",
                "b" | "billion" | "billions" => "1000000000",
                _ => "1000000000000",
            };
            format!("({coefficient} * {multiplier})")
        })
        .into_owned()
}

fn rate(base: &str, quote: &str) -> Result<f64, &'static str> {
    let key = format!("rate-v2-{base}-{quote}.json");
    let now = host::unix_time();
    let cached = load_cache::<CachedRate>(&key)
        .filter(|entry| is_valid_rate(entry.rate))
        .or_else(|| load_cache::<CachedRates>(&format!("rates-v2-{base}.json"))?.rate_for(quote));
    let (value, refreshed) = resolve_rate(cached, now, || request_rate(base, quote))?;
    if let Some(entry) = refreshed
        && let Ok(bytes) = serde_json::to_vec(&entry)
    {
        let _ = host::cache_put(&key, &bytes);
    }
    Ok(value)
}

impl CachedRates {
    fn rate_for(&self, quote: &str) -> Option<CachedRate> {
        let rate = *self.rates.get(quote)?;
        is_valid_rate(rate).then_some(CachedRate {
            rate,
            fetched_at: self.fetched_at,
        })
    }
}

fn load_cache<T: serde::de::DeserializeOwned>(key: &str) -> Option<T> {
    serde_json::from_slice(&host::cache_get(key).ok().flatten()?).ok()
}

fn resolve_rate(
    cached: Option<CachedRate>,
    now: u64,
    fetch: impl FnOnce() -> Result<f64, &'static str>,
) -> Result<(f64, Option<CachedRate>), &'static str> {
    if let Some(entry) = cached
        && entry.fetched_at != 0
        && now.saturating_sub(entry.fetched_at) <= RATE_CACHE_TTL_SECONDS
    {
        return Ok((entry.rate, None));
    }
    match fetch() {
        Ok(rate) => Ok((
            rate,
            Some(CachedRate {
                rate,
                fetched_at: now,
            }),
        )),
        Err(error) => cached.map(|entry| (entry.rate, None)).ok_or(error),
    }
}

fn request_rate(base: &str, quote: &str) -> Result<f64, &'static str> {
    let request = host::HttpRequest {
        method: "GET".into(),
        url: format!("https://api.frankfurter.dev/v2/rate/{base}/{quote}"),
        headers: Vec::new(),
        body: Vec::new(),
    };
    let unavailable = "Check the currency codes or try again later.";
    let response = host::request(&request).map_err(|_| unavailable)?;
    if response.status != 200 {
        return Err(unavailable);
    }
    parse_rate(&response.body, base, quote)
}

fn parse_rate(body: &[u8], base: &str, quote: &str) -> Result<f64, &'static str> {
    const INVALID_RATE: &str = "Frankfurter returned an invalid rate. Try again later.";

    let entry: LatestRate = serde_json::from_slice(body).map_err(|_| INVALID_RATE)?;
    (entry.base == base && entry.quote == quote && is_valid_rate(entry.rate))
        .then_some(entry.rate)
        .ok_or(INVALID_RATE)
}
fn is_valid_rate(rate: f64) -> bool {
    rate.is_finite() && rate > 0.0
}

fn format_currency_amount(value: f64) -> String {
    let formatted = format!("{value:.2}");
    group_digits(if formatted == "-0.00" {
        "0.00"
    } else {
        &formatted
    })
}

fn group_digits(number: &str) -> String {
    let (sign, digits) = number
        .strip_prefix('-')
        .map_or(("", number), |digits| ("-", digits));
    let (integer, fraction) = digits.split_at(digits.find('.').unwrap_or(digits.len()));
    let mut grouped = String::with_capacity(number.len() + integer.len().saturating_sub(1) / 3);
    grouped.push_str(sign);
    for (index, digit) in integer.bytes().enumerate() {
        if index != 0 && (integer.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(char::from(digit));
    }
    grouped.push_str(fraction);
    grouped
}

fn format_number(value: f64) -> String {
    if (value - value.round()).abs() < 1e-10 {
        format!("{value:.0}")
    } else {
        format!("{value:.6}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    }
}

bindings::export!(Component with_types_in bindings);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_currency_query() {
        for (query, amount, base, quote) in [
            ("25 brl to usd", 25.0, "BRL", "USD"),
            ("10usd to brl", 10.0, "USD", "BRL"),
            ("1,250.50EUR to USD", 1250.5, "EUR", "USD"),
            ("100k * 2 + 500 brl to usd", 200_500.0, "BRL", "USD"),
            ("100k * 2 + 50025 brl to usd", 250_025.0, "BRL", "USD"),
            ("(25 + 15) * 2 usd to brl", 80.0, "USD", "BRL"),
            ("2 * (3 + 4)EUR to brl", 14.0, "EUR", "BRL"),
            ("\t(2.5K+500)*2EUR  TO\u{2003} brl ", 6000.0, "EUR", "BRL"),
            ("100kbrl to usd", 100_000.0, "BRL", "USD"),
            (
                "1.5m + 1B - 1 million brl to usd",
                1_000_500_000.0,
                "BRL",
                "USD",
            ),
            ("(5 + 5)% of 1,250.50 brl to usd", 125.05, "BRL", "USD"),
            ("2 * 5% usd to brl", 0.1, "USD", "BRL"),
            ("50% usd to brl", 0.5, "USD", "BRL"),
            ("10% 200 usd to brl", 20.0, "USD", "BRL"),
            ("10% 100k usd to brl", 10_000.0, "USD", "BRL"),
            ("10% 2 thousands usd to brl", 200.0, "USD", "BRL"),
            ("-10x2.5 eur to brl", -25.0, "EUR", "BRL"),
            ("100k x (2 + 1) brl to usd", 300_000.0, "BRL", "USD"),
            ("2 thousand x 4 brl to usd", 8_000.0, "BRL", "USD"),
            ("2k^2 brl to usd", 4_000_000.0, "BRL", "USD"),
            ("2k / 4k brl to usd", 0.5, "BRL", "USD"),
            ("1e-2k brl to usd", 10.0, "BRL", "USD"),
            ("sqrt(9) eur to brl", 3.0, "EUR", "BRL"),
            ("1/3 usd to brl", 1.0 / 3.0, "USD", "BRL"),
            ("1e-30/3 usd to brl", 1.0e-30 / 3.0, "USD", "BRL"),
        ] {
            let (actual, from, to) = parse(query).unwrap_or_else(|| panic!("{query}"));
            assert!(
                (actual - amount).abs() <= amount.abs() * f64::EPSILON,
                "{query}: {actual}"
            );
            assert_eq!((from.as_str(), to.as_str()), (base, quote), "{query}");
        }
    }

    #[test]
    fn ignores_invalid_amounts_and_non_currency_conversions() {
        for query in [
            "brl to usd",
            "25 dollars to usd",
            "25 brl to usdx",
            "25 b€ to usd",
            "25 brl in usd",
            "2 * 4 gal to cup",
            "2 * 4 GAL to CUP",
            "1 / 0 brl to usd",
            "sqrt(-1) brl to usd",
            "1e310 brl to usd",
            "NaN brl to usd",
            "18 kg brl to usd",
            "18 m brl to usd",
            "1; 2 brl to usd",
            "x = 2 brl to usd",
            "2 USD brl to usd",
        ] {
            assert!(parse(query).is_none(), "{query}");
        }
    }

    #[test]
    fn same_currency_math_returns_an_exclusive_copy_action_without_host_calls() {
        let response = Component::query(QueryContext {
            query: "100k * 2 + 500.1251 USD to USD".into(),
            max_results: 10,
            locale: None,
            settings_json: "{}".into(),
        })
        .unwrap();
        assert!(response.exclusive);
        let [result] = response.results.as_slice() else {
            panic!("expected one conversion result");
        };
        assert_eq!(result.title, "200,500.13 USD");
        assert_eq!(result.id, "currency:200500.1251:USD:USD");
        assert_eq!(
            result.subtitle,
            "Convert 200,500.1251 USD to USD with Frankfurter"
        );
        assert!(matches!(&result.action, Action::CopyText(text) if text == "200,500.13 USD"));
    }

    #[test]
    fn parses_the_requested_rate_from_frankfurter_v2() {
        let rate = parse_rate(
            br#"{"date":"2026-11-20","base":"ARS","quote":"BRL","rate":0.003775}"#,
            "ARS",
            "BRL",
        )
        .unwrap();
        assert_eq!(format_currency_amount(7400.0 * rate), "27.94");
    }

    #[test]
    fn currency_results_group_thousands_and_keep_two_decimal_places() {
        for (value, expected) in [
            (12.0, "12.00"),
            (5.4, "5.40"),
            (-5.436, "-5.44"),
            (-0.001, "0.00"),
            (999.99, "999.99"),
            (999.996, "1,000.00"),
            (10_000.0, "10,000.00"),
            (-1_234_567.899, "-1,234,567.90"),
        ] {
            assert_eq!(format_currency_amount(value), expected);
        }
    }

    #[test]
    fn rejects_wrong_pair_and_invalid_rates() {
        for response in [
            r#"{"amount":1.0,"base":"ARS","rates":{"BRL":0.003775}}"#,
            r#"[]"#,
            r#"[{"base":"USD","quote":"BRL","rate":5.4}]"#,
            r#"{"base":"USD","quote":"BRL","rate":5.4}"#,
            r#"{"base":"ARS","quote":"EUR","rate":0.003775}"#,
            r#"{"base":"ARS","quote":"BRL","rate":0}"#,
            r#"{"base":"ARS","quote":"BRL","rate":-0.5}"#,
            r#"{"base":"ARS","quote":"BRL","rate":1e400}"#,
        ] {
            assert!(
                parse_rate(response.as_bytes(), "ARS", "BRL").is_err(),
                "{response}"
            );
        }
    }

    #[test]
    fn fresh_caches_skip_the_network_even_after_a_clock_change() {
        let cache = CachedRate {
            rate: 5.4,
            fetched_at: 100,
        };
        for now in [99, 100 + RATE_CACHE_TTL_SECONDS] {
            let (value, update) =
                resolve_rate(Some(cache), now, || panic!("unexpected HTTP request")).unwrap();
            assert_eq!(value, 5.4);
            assert!(update.is_none());
        }
    }

    #[test]
    fn expired_cache_refreshes_and_falls_back_on_failure() {
        let cache = CachedRate {
            rate: 5.4,
            fetched_at: 100,
        };
        let now = 101 + RATE_CACHE_TTL_SECONDS;
        for cached in [None, Some(cache)] {
            let (value, refreshed) = resolve_rate(cached, now, || Ok(5.5)).unwrap();
            assert_eq!(value, 5.5);
            let bytes = serde_json::to_vec(&refreshed.unwrap()).unwrap();
            let entry: CachedRate = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(entry.rate, 5.5);
            assert_eq!(entry.fetched_at, now);
        }
        let (value, refreshed) = resolve_rate(Some(cache), now, || Err("offline")).unwrap();
        assert_eq!(value, 5.4);
        assert!(refreshed.is_none());
        assert_eq!(
            resolve_rate(None, now, || Err("offline")).err(),
            Some("offline")
        );
    }

    #[test]
    fn earlier_per_base_tables_remain_usable_even_without_timestamps() {
        let legacy: CachedRates =
            serde_json::from_str(r#"{"rates":{"EUR":0.9,"BRL":5.4,"ARS":-1}}"#).unwrap();
        assert_eq!(legacy.rate_for("EUR").unwrap().rate, 0.9);
        assert!(legacy.rate_for("JPY").is_none());
        assert!(legacy.rate_for("ARS").is_none());
        let (value, refreshed) =
            resolve_rate(legacy.rate_for("BRL"), 1, || Err("offline")).unwrap();
        assert_eq!(value, 5.4);
        assert!(refreshed.is_none());
    }
}
