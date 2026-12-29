//! Changes ingredient amounts for a different number of servings.
//!
//! Only amounts that are clearly quantities are changed: "2 (15 oz) cans"
//! becomes "4 (15 oz) cans", with the size of a can left alone.

use std::sync::LazyLock;

use regex::Regex;

pub const NUMBER: &str = r"(?:(?:\d+\s*[-\s]\s*)?\d+\s*[/⁄]\s*[1-9]\d*|\d*\s*[¼½¾⅓⅔⅛⅜⅝⅞⅕⅖⅗⅘⅙⅚]|\d{1,3}(?:,\d{3})+|\d*\.\d+|\d+)";
const MEASURE: &str = r"(?i:cups?|tablespoons?|tbsps?|tbs|teaspoons?|tsps?|fl\.?\s*oz|ounces?|oz|pounds?|lbs?|grams?|g|kilograms?|kg|milliliters?|millilitres?|ml|cl|dl|liters?|litres?|l|quarts?|qts?|pints?|pts?|gallons?)\b";

const FRACTIONS: [(f64, &str); 9] = [
    (1.0 / 8.0, "⅛"),
    (1.0 / 4.0, "¼"),
    (1.0 / 3.0, "⅓"),
    (3.0 / 8.0, "⅜"),
    (1.0 / 2.0, "½"),
    (5.0 / 8.0, "⅝"),
    (2.0 / 3.0, "⅔"),
    (3.0 / 4.0, "¾"),
    (7.0 / 8.0, "⅞"),
];

/// Builds a pattern, filling in `RANGE` ("2" or "2-3") and `MEASURE`.
pub fn pattern(text: &str) -> Regex {
    Regex::new(
        &text
            .replace(
                "RANGE",
                &format!(r"{NUMBER}(?:\s*(?:-|–|—|\bto\b|\bor\b)\s*{NUMBER})?"),
            )
            .replace("MEASURE", MEASURE),
    )
    .expect("patterns in this file are valid")
}

/// The number of servings in text such as "4 servings" or "Serves 4-6".
pub fn servings_in(text: &str) -> Option<f64> {
    first_number(text).filter(|servings| *servings <= 10_000.0)
}

fn first_number(text: &str) -> Option<f64> {
    static FIRST: LazyLock<Regex> = LazyLock::new(|| pattern(NUMBER));
    let value = value(FIRST.find(text)?.as_str())?;
    (value > 0.0).then_some(value)
}

/// "4-6 servings" for twice as many people is "8-12 servings".
pub fn servings_text(text: &str, factor: f64) -> String {
    static FIRST: LazyLock<Regex> = LazyLock::new(|| pattern("RANGE"));
    match FIRST.find(text) {
        Some(found) => {
            let after = plural(
                &text[found.end()..],
                amount(found.as_str(), factor, false).1,
            );
            let number = amount(found.as_str(), factor, false).0;
            format!("{}{number}{after}", &text[..found.start()])
        }
        None => text.to_owned(),
    }
}

/// A whole number without decimals, such as "4", or up to two decimals.
pub fn plain(value: f64) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// The ingredient with its amounts changed, or `None` if none was found.
pub fn ingredient(line: &str, factor: f64) -> Option<String> {
    static START: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r"^\s*(?:(?i:about|approximately|approx\.?|around|~)\s*)?(RANGE)")
    });
    static END: LazyLock<Regex> = LazyLock::new(|| pattern(r"[\s:–—-](RANGE)\s*MEASURE\.?\s*$"));
    static HAS_MEASURE: LazyLock<Regex> = LazyLock::new(|| pattern(r"^\s*MEASURE"));

    if let Some(found) = START.captures(line).and_then(|found| found.get(1)) {
        let rest = &line[found.end()..];
        let measured = HAS_MEASURE.is_match(rest);
        // "1-inch piece", "2% milk" and "7up" don't start with an amount.
        let mut following = rest.chars();
        let is_amount = measured
            || match following.next() {
                Some('%' | '°' | '"' | '”' | '\'' | '/') => false,
                Some('-') => !following.next().is_some_and(char::is_alphabetic),
                Some(c) => !c.is_alphabetic(),
                None => true,
            };
        if !is_amount || first_number(found.as_str()).is_none() {
            return None;
        }
        let (number, is_many) = amount(found.as_str(), factor, is_metric(rest));
        let rest = plural(&later_amounts(rest, factor, measured), is_many);
        return Some(format!("{}{number}{rest}", &line[..found.start()]));
    }
    // "Flour: 200 g"
    let found = END.captures(line)?.get(1)?;
    let rest = &line[found.end()..];
    let (number, is_many) = amount(found.as_str(), factor, is_metric(rest));
    Some(format!(
        "{}{number}{}",
        &line[..found.start()],
        plural(rest, is_many)
    ))
}

/// Amounts that go with the first: "1 cup (240 ml)", "1 cup plus 2 tbsp",
/// "1 lb tomatoes (about 5)".
fn later_amounts(rest: &str, factor: f64, measured: bool) -> String {
    static SAME_AMOUNT: LazyLock<Regex> = LazyLock::new(|| {
        pattern(r"^(\s*MEASURE\.?\s*(?:\(|/)\s*(?:(?i:about|approx\.?|~)\s*)?)(RANGE)(\s*MEASURE)")
    });
    static MORE: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"((?:\b(?i:plus|and|or)|\+|&)\s+)(RANGE)(\s*MEASURE)"));
    static COUNT: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"(\((?i:about|approx\.?|~)\s*)(RANGE)(\s*\))"));

    let change = |found: &regex::Captures| {
        let (number, is_many) = amount(&found[2], factor, is_metric(&found[3]));
        format!("{}{number}{}", &found[1], plural(&found[3], is_many))
    };
    let mut rest = MORE.replace_all(rest, change).into_owned();
    if measured {
        rest = SAME_AMOUNT.replace(&rest, change).into_owned();
        rest = COUNT.replace(&rest, change).into_owned();
    }
    rest
}

/// Scales "2" or "2-3". Also says whether the result is more than one.
fn amount(text: &str, factor: f64, metric: bool) -> (String, bool) {
    static EACH: LazyLock<Regex> = LazyLock::new(|| pattern(NUMBER));
    let mut largest = 0.0_f64;
    let text = EACH.replace_all(text, |found: &regex::Captures| match value(&found[0]) {
        Some(value) => {
            let value = value * factor;
            largest = largest.max(value);
            written(value, metric || found[0].contains('.'))
        }
        None => found[0].to_owned(),
    });
    (text.into_owned(), largest > 1.0)
}

pub fn value(text: &str) -> Option<f64> {
    let text = text.trim().replace(',', "").replace('⁄', "/");
    let vulgar = |c: char| {
        Some(match c {
            '¼' => 0.25,
            '½' => 0.5,
            '¾' => 0.75,
            '⅓' => 1.0 / 3.0,
            '⅔' => 2.0 / 3.0,
            '⅛' => 0.125,
            '⅜' => 0.375,
            '⅝' => 0.625,
            '⅞' => 0.875,
            '⅕' => 0.2,
            '⅖' => 0.4,
            '⅗' => 0.6,
            '⅘' => 0.8,
            '⅙' => 1.0 / 6.0,
            '⅚' => 5.0 / 6.0,
            _ => return None,
        })
    };
    let whole = |text: &str| match text.trim() {
        "" => Some(0.0),
        text => text.parse::<f64>().ok(),
    };
    if let Some(part) = text.chars().last().and_then(vulgar) {
        let last = text.char_indices().last()?.0;
        return Some(whole(&text[..last])? + part);
    }
    let Some((top, bottom)) = text.split_once('/') else {
        return text.parse().ok();
    };
    let (before, top) = match top.trim().rsplit_once([' ', '-']) {
        Some((before, top)) => (whole(before.trim_end_matches([' ', '-']))?, top),
        None => (0.0, top.trim()),
    };
    Some(before + top.parse::<f64>().ok()? / bottom.trim().parse::<f64>().ok()?)
}

fn written(value: f64, decimal: bool) -> String {
    let (whole, part) = (value.floor(), value.fract());
    if !decimal {
        if part < 0.02 && whole > 0.0 {
            return plain(whole);
        }
        if part > 0.98 {
            return plain(whole + 1.0);
        }
        let nearest = FRACTIONS
            .iter()
            .min_by(|a, b| (a.0 - part).abs().total_cmp(&(b.0 - part).abs()));
        // Only when it is as good as exact for cooking.
        if let Some((fraction, sign)) = nearest
            && (fraction - part).abs() / value < 0.03
        {
            return if whole > 0.0 {
                format!("{}{sign}", plain(whole))
            } else {
                (*sign).to_owned()
            };
        }
    }
    match value {
        20.0.. => plain(value.round()),
        3.0.. => plain((value * 10.0).round() / 10.0),
        _ => plain(value),
    }
}

/// The simplest amount within 6% that measuring cups and spoons can make:
/// a whole number if possible, then halves, thirds and quarters, then eighths.
pub fn kitchen_number(value: f64) -> String {
    let whole = value.floor();
    let is_close = |part: f64| (whole + part - value).abs() / value < 0.06;
    if whole > 0.0 && is_close(0.0) {
        return plain(whole);
    }
    if is_close(1.0) {
        return plain(whole + 1.0);
    }
    let whole_text = if whole > 0.0 {
        plain(whole)
    } else {
        String::new()
    };
    let halves_first: [&[usize]; 3] = [&[4], &[1, 2, 6, 7], &[0, 3, 5, 8]];
    for parts in halves_first {
        let close = parts.iter().map(|index| FRACTIONS[*index]);
        let distance = |part: f64| (whole + part - value).abs();
        let nearest = close
            .filter(|(part, _)| is_close(*part))
            .min_by(|a, b| distance(a.0).total_cmp(&distance(b.0)));
        if let Some((_, sign)) = nearest {
            return format!("{whole_text}{sign}");
        }
    }
    written(value, true)
}

fn is_metric(rest: &str) -> bool {
    static METRIC: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\s*(?i:g|grams?|kg|kilograms?|ml|cl|dl|l|milliliters?|millilitres?|liters?|litres?)\b").unwrap()
    });
    METRIC.is_match(rest)
}

/// "1 cup" but "2 cups". Only for words where adding an s is right.
fn plural(rest: &str, is_many: bool) -> String {
    static WORD: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(\s*(?:\([^)]*\)\s*)?)(?i:(cup|tablespoon|teaspoon|pound|ounce|quart|pint|gallon|gram|clove|can|slice|stick|package|serving|cookie|muffin|piece)(s?))\b").unwrap()
    });
    let Some(found) = WORD.captures(rest) else {
        return rest.to_owned();
    };
    let end = found.get(0).map_or(0, |all| all.end());
    let s = if is_many { "s" } else { "" };
    format!("{}{}{s}{}", &found[1], &found[2], &rest[end..])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts_are_scaled() {
        for (line, factor, expected) in [
            ("1 cup flour", 2.0, "2 cups flour"),
            ("2 cups flour", 0.5, "1 cup flour"),
            ("1/2 cup milk", 3.0, "1½ cups milk"),
            ("1 1/3 cups beer", 2.0, "2⅔ cups beer"),
            ("5-1/2 cups broth", 2.0, "11 cups broth"),
            ("1 ½ tablespoon mayo", 2.0, "3 tablespoons mayo"),
            ("½ tsp salt", 0.5, "¼ tsp salt"),
            ("1⁄4 cup oil", 2.0, "½ cup oil"),
            ("6-8 strips bacon", 0.5, "3-4 strips bacon"),
            ("2 to 3 carrots", 2.0, "4 to 6 carrots"),
            ("5.5 pounds pot roast", 2.0, "11 pounds pot roast"),
            ("0.25 cup parmesan", 3.0, "0.75 cup parmesan"),
            ("250g butter", 1.5, "375g butter"),
            ("1,000 ml water", 2.0, "2000 ml water"),
            ("About 2 cups rice", 2.0, "About 4 cups rice"),
            ("Flour: 200 g", 2.0, "Flour: 400 g"),
            ("3 eggs", 0.5, "1½ eggs"),
            ("1/3 cup oil", 1.25, "0.42 cup oil"),
        ] {
            assert_eq!(
                ingredient(line, factor).as_deref(),
                Some(expected),
                "{line}"
            );
        }
    }

    #[test]
    fn sizes_are_left_alone() {
        for (line, expected) in [
            ("2 (10.5 ounce) cans soup", "4 (10.5 ounce) cans soup"),
            ("1 (14.5 oz) can tomatoes", "2 (14.5 oz) cans tomatoes"),
            ("2 1-inch-thick tuna steaks", "4 1-inch-thick tuna steaks"),
            (
                "2 pork tenderloins (about 1 lb each)",
                "4 pork tenderloins (about 1 lb each)",
            ),
            (
                "1 mango - cut into 1/2 inch cubes",
                "2 mango - cut into 1/2 inch cubes",
            ),
        ] {
            assert_eq!(ingredient(line, 2.0).as_deref(), Some(expected), "{line}");
        }
        for line in [
            "salt to taste",
            "1-inch piece ginger",
            "2% milk",
            "7up",
            "00 flour",
            "One lemon",
        ] {
            assert_eq!(ingredient(line, 2.0), None, "{line}");
        }
    }

    #[test]
    fn matching_amounts_change_together() {
        for (line, expected) in [
            ("1 lb. (500g) cod", "2 lb. (1000g) cod"),
            ("1 cup / 240 ml milk", "2 cups / 480 ml milk"),
            (
                "1 cup plus 2 tablespoons sugar",
                "2 cups plus 4 tablespoons sugar",
            ),
            ("1 tsp salt and 1 tsp pepper", "2 tsp salt and 2 tsp pepper"),
            (
                "1 tablespoon fresh dill, or 2 teaspoons dried",
                "2 tablespoons fresh dill, or 4 teaspoons dried",
            ),
            (
                "1 1/4 lbs tomatoes* (about 5 - 6)",
                "2½ lbs tomatoes* (about 10 - 12)",
            ),
        ] {
            assert_eq!(ingredient(line, 2.0).as_deref(), Some(expected), "{line}");
        }
    }

    #[test]
    fn servings_are_read_and_rewritten() {
        assert_eq!(servings_in("4 servings"), Some(4.0));
        assert_eq!(servings_in("Serves 4-6"), Some(4.0));
        assert_eq!(servings_in("a crowd"), None);
        assert_eq!(servings_in("0"), None);
        assert_eq!(servings_text("1 serving", 4.0), "4 servings");
        assert_eq!(servings_text("Serves 4-6", 2.0), "Serves 8-12");
        assert_eq!(servings_text("24 cookies", 0.5), "12 cookies");
    }
}
