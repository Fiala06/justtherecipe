//! Converts ingredient amounts and oven temperatures between US and metric.

use std::sync::LazyLock;

use regex::{Captures, Regex};

use crate::scale::{NUMBER, kitchen_number, pattern, value};

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Units {
    /// Whatever the recipe says.
    #[default]
    AsWritten,
    Us,
    Metric,
}

enum Kind {
    /// Teaspoons and tablespoons, which both systems use.
    Spoon,
    /// Millilitres in one of these.
    UsVolume(f64),
    MetricVolume(f64),
    /// Grams in one of these.
    UsWeight(f64),
    MetricWeight(f64),
}

fn kind(measure: &str) -> Kind {
    let measure = measure.to_lowercase();
    let first = measure.trim_end_matches('.');
    match first {
        _ if first.starts_with("fl") => Kind::UsVolume(29.57),
        "cup" | "cups" => Kind::UsVolume(240.0),
        _ if first.starts_with("pint") || first.starts_with("pt") => Kind::UsVolume(473.2),
        _ if first.starts_with('q') => Kind::UsVolume(946.4),
        _ if first.starts_with("gal") => Kind::UsVolume(3785.0),
        "oz" | "ounce" | "ounces" => Kind::UsWeight(28.35),
        "lb" | "lbs" | "pound" | "pounds" => Kind::UsWeight(453.6),
        _ if first.starts_with('k') => Kind::MetricWeight(1000.0),
        _ if first.starts_with('g') => Kind::MetricWeight(1.0),
        _ if first.starts_with("ml") || first.starts_with("milli") => Kind::MetricVolume(1.0),
        "cl" => Kind::MetricVolume(10.0),
        "dl" => Kind::MetricVolume(100.0),
        _ if first.starts_with('l') => Kind::MetricVolume(1000.0),
        _ => Kind::Spoon,
    }
}

/// The ingredient in the wanted units. Package sizes such as "(15 oz) can"
/// stay, because that is what the label in the shop says.
pub fn ingredient(line: &str, units: Units) -> String {
    static ANY: LazyLock<Regex> = LazyLock::new(|| pattern(r"RANGE\s*(MEASURE)"));
    static AMOUNT: LazyLock<Regex> = LazyLock::new(|| {
        pattern(
            r"(^\s*(?:(?i:about|approximately|approx\.?|around|~)\s*)?|\b(?i:plus|and|or)\s+|[+&:–—]\s*)(RANGE)\s*(MEASURE\.?)",
        )
    });
    let wanted_already = ANY.captures_iter(line).any(|found| {
        matches!(
            (units, kind(&found[1])),
            (Units::Us, Kind::UsVolume(_) | Kind::UsWeight(_))
                | (Units::Metric, Kind::MetricVolume(_) | Kind::MetricWeight(_))
        )
    });
    // "1 lb (450 g)" already says both.
    if units == Units::AsWritten || wanted_already {
        return line.to_owned();
    }
    AMOUNT
        .replace_all(line, |found: &Captures| {
            match converted(&found[2], kind(&found[3]), units) {
                Some(amount) => format!("{}{amount}", &found[1]),
                None => found[0].to_owned(),
            }
        })
        .into_owned()
}

/// "1-2" and cups, in millilitres, is "240-480 ml".
fn converted(range: &str, from: Kind, units: Units) -> Option<String> {
    static EACH: LazyLock<Regex> = LazyLock::new(|| pattern(NUMBER));
    let largest = EACH
        .find_iter(range)
        .filter_map(|number| value(number.as_str()))
        .fold(0.0, f64::max);

    let (factor, size, unit): (f64, f64, &str) = match (units, from) {
        (Units::Metric, Kind::UsVolume(ml)) => match largest * ml {
            1000.0.. => (ml, 1000.0, "l"),
            _ => (ml, 1.0, "ml"),
        },
        (Units::Metric, Kind::UsWeight(grams)) => match largest * grams {
            1000.0.. => (grams, 1000.0, "kg"),
            _ => (grams, 1.0, "g"),
        },
        (Units::Us, Kind::MetricVolume(ml)) => match largest * ml {
            ..14.0 => (ml, 4.93, "tsp"),
            ..55.0 => (ml, 14.79, "tbsp"),
            _ => (ml, 240.0, "cup"),
        },
        (Units::Us, Kind::MetricWeight(grams)) => match largest * grams {
            ..440.0 => (grams, 28.35, "oz"),
            _ => (grams, 453.6, "lb"),
        },
        _ => return None,
    };
    let is_us = units == Units::Us;
    let numbers = EACH.replace_all(range, |found: &Captures| match value(&found[0]) {
        Some(value) if is_us => kitchen_number(value * factor / size),
        Some(value) => rounded(value * factor, size),
        None => found[0].to_owned(),
    });
    let plural = if unit == "cup" && largest * factor / size > 1.06 {
        "s"
    } else {
        ""
    };
    Some(format!("{numbers} {unit}{plural}"))
}

/// Rounds grams or millilitres the way a cook would measure them.
fn rounded(value: f64, size: f64) -> String {
    let step = match value {
        ..10.0 => 1.0,
        ..100.0 => 5.0,
        ..1000.0 => 10.0,
        ..10_000.0 => 50.0,
        _ => 500.0,
    };
    let value = ((value / step).round() * step).max(1.0);
    crate::scale::plain(value / size)
}

/// Changes "350°F" to "175°C" and back, in instructions.
pub fn temperatures(text: &str, units: Units) -> String {
    static TEMPERATURE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\b(?:(\d{2,3})(\s*(?:-|–|to)\s*))?(\d{2,3})\s*(?:(?:°|º|˚|(?i:degrees?))\s*(F|C|(?i:fahrenheit|celsius))|(F))\b",
        )
        .unwrap()
    });
    let is_fahrenheit = |found: &Captures| {
        let letter = found.get(4).or(found.get(5)).map_or("", |m| m.as_str());
        letter.starts_with(['F', 'f'])
    };
    let mut kinds = TEMPERATURE
        .captures_iter(text)
        .map(|found| is_fahrenheit(&found));
    let wanted = match units {
        Units::AsWritten => return text.to_owned(),
        Units::Us => true,
        Units::Metric => false,
    };
    // "500°F/260°C" already says both.
    if kinds.any(|fahrenheit| fahrenheit == wanted) {
        return text.to_owned();
    }
    let convert = |number: &str| {
        let number: f64 = number.parse().unwrap_or(0.0);
        // Exact for the inside of meat, where a few degrees matter.
        let exact = if wanted {
            number * 1.8 + 32.0
        } else {
            (number - 32.0) / 1.8
        };
        let step = if number < if wanted { 100.0 } else { 200.0 } {
            1.0
        } else {
            5.0
        };
        crate::scale::plain((exact / step).round() * step)
    };
    TEMPERATURE
        .replace_all(text, |found: &Captures| {
            let from = found.get(1).map_or(String::new(), |number| {
                format!("{}{}", convert(number.as_str()), &found[2])
            });
            format!(
                "{from}{}°{}",
                convert(&found[3]),
                if wanted { "F" } else { "C" }
            )
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn us_becomes_metric() {
        for (line, expected) in [
            ("1 cup flour", "240 ml flour"),
            ("1½ cups milk", "360 ml milk"),
            ("1/4 cup sugar", "60 ml sugar"),
            ("2 lbs. white fish", "910 g white fish"),
            ("5.5 pounds pot roast", "2.5 kg pot roast"),
            ("1 ounce almonds", "30 g almonds"),
            ("2 gallons water", "7.55 l water"),
            ("1-2 cups stock", "240-480 ml stock"),
            ("1/2 cup, mayonnaise", "120 ml, mayonnaise"),
            (
                "1 cup plus 2 tablespoons sugar",
                "240 ml plus 2 tablespoons sugar",
            ),
        ] {
            assert_eq!(ingredient(line, Units::Metric), expected);
        }
    }

    #[test]
    fn metric_becomes_us() {
        for (line, expected) in [
            ("250 ml milk", "1 cup milk"),
            ("500 ml stock", "2 cups stock"),
            ("100g butter", "3½ oz butter"),
            ("1 kg potatoes", "2¼ lb potatoes"),
            ("15 ml oil", "1 tbsp oil"),
            ("5 ml vanilla", "1 tsp vanilla"),
            ("Flour: 200 g", "Flour: 7 oz"),
        ] {
            assert_eq!(ingredient(line, Units::Us), expected);
        }
    }

    #[test]
    fn other_amounts_stay_as_written() {
        for line in [
            "2 (10.5 ounce) cans soup",
            "1 lb. (500g) cod",
            "2 tablespoons oil",
            "3 eggs",
            "2 1-inch-thick tuna steaks",
            "salt",
        ] {
            assert_eq!(ingredient(line, Units::Metric), line);
        }
        assert_eq!(ingredient("1 cup milk", Units::Us), "1 cup milk");
        assert_eq!(ingredient("1 cup milk", Units::AsWritten), "1 cup milk");
    }

    #[test]
    fn temperatures_are_converted() {
        for (text, units, expected) in [
            ("Bake at 350°F.", Units::Metric, "Bake at 175°C."),
            (
                "Preheat to 350-375 degrees F",
                Units::Metric,
                "Preheat to 175-190°C",
            ),
            ("Until 165°F inside", Units::Metric, "Until 74°C inside"),
            (
                "Heat to 400F for 20 min",
                Units::Metric,
                "Heat to 205°C for 20 min",
            ),
            ("Bake at 180 °C", Units::Us, "Bake at 355°F"),
            (
                "At 500°F/260°C for 10",
                Units::Metric,
                "At 500°F/260°C for 10",
            ),
            (
                "Cook 45 to 50 minutes",
                Units::Metric,
                "Cook 45 to 50 minutes",
            ),
        ] {
            assert_eq!(temperatures(text, units), expected);
        }
    }
}
