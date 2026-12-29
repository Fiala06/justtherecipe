//! Finds the recipe in a page's HTML.
//!
//! Most recipe sites describe the recipe for search engines, either as JSON-LD
//! or as microdata. Those are read first. For pages with neither, the lists
//! under headings such as "Ingredients" and "Directions" are used.

use std::sync::LazyLock;

use regex::Regex;
use scraper::{ElementRef, Html, Node, Selector};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Also the format of a recipe in the cookbook file and in imported files.
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Recipe {
    pub title: String,
    pub source_url: Option<String>,
    pub image_url: Option<String>,
    pub servings: Option<String>,
    pub total_time: Option<String>,
    pub ingredients: Vec<Section>,
    pub steps: Vec<Section>,
    pub notes: Option<String>,
    pub collections: Vec<String>,
    #[serde(skip)]
    pub found_by: &'static str,
}

impl Section {
    /// Lists as plain text for editing: a line per item, `# ` before headings.
    pub fn to_text(sections: &[Section], gap: &str) -> String {
        let mut blocks = Vec::new();
        for (index, section) in sections.iter().enumerate() {
            let items: Vec<String> = section
                .items
                .iter()
                .map(|item| item.split_whitespace().collect::<Vec<_>>().join(" "))
                .collect();
            let mut text = items.join(gap);
            match &section.name {
                Some(name) => text = format!("# {name}\n{text}"),
                // A bare # ends the section before it.
                None if index > 0 => text = format!("#\n{text}"),
                None => {}
            }
            blocks.push(text);
        }
        blocks.join("\n\n")
    }

    pub fn from_text(text: &str) -> Vec<Section> {
        let mut sections = vec![Section::default()];
        for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
            if line == "#" || line.starts_with("# ") {
                let name = line[1..].trim();
                sections.push(Section {
                    name: (!name.is_empty()).then(|| name.to_owned()),
                    items: Vec::new(),
                });
            } else if let Some(section) = sections.last_mut() {
                section.items.push(line.to_owned());
            }
        }
        sections.retain(|section| !section.items.is_empty());
        sections
    }
}

/// A list with an optional heading, such as "For the sauce".
#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Section {
    pub name: Option<String>,
    pub items: Vec<String>,
}

pub fn extract(html: &str) -> Option<Recipe> {
    let page = Html::parse_document(html);
    let readers: [fn(&Html) -> Option<Recipe>; 3] = [from_json_ld, from_microdata, from_headings];

    let mut best = Recipe::default();
    for reader in readers {
        let Some(found) = reader(&page) else { continue };
        if best.ingredients.is_empty() && best.steps.is_empty() {
            best = found;
        } else {
            // An earlier reader found half of the recipe; fill in the rest.
            if best.ingredients.is_empty() {
                best.ingredients = found.ingredients;
            }
            if best.steps.is_empty() {
                best.steps = found.steps;
            }
        }
        if !best.ingredients.is_empty() && !best.steps.is_empty() {
            break;
        }
    }
    if best.ingredients.is_empty() && best.steps.is_empty() {
        return None;
    }
    if best.title.is_empty() {
        best.title = page_title(&page).unwrap_or_else(|| "Recipe".into());
    }
    if best.image_url.is_none() {
        best.image_url = page
            .select(&css("meta[property='og:image']"))
            .find_map(|meta| meta.attr("content").map(str::to_owned));
    }
    Some(best)
}

// ---- JSON-LD ----

fn from_json_ld(page: &Html) -> Option<Recipe> {
    let mut recipes = Vec::new();
    for script in page.select(&css("script[type*='ld+json' i]")) {
        if let Some(data) = parse_json(&script.text().collect::<String>()) {
            collect_recipes(&data, &mut recipes);
        }
    }
    // Pages can also list related recipes, usually with little detail.
    recipes
        .into_iter()
        .rev()
        .max_by_key(|recipe| {
            let filled =
                !recipe.ingredients.is_empty() as usize + !recipe.steps.is_empty() as usize;
            (filled, count(&recipe.ingredients))
        })
        .filter(|recipe| !recipe.ingredients.is_empty() || !recipe.steps.is_empty())
}

fn parse_json(text: &str) -> Option<Value> {
    let text = text
        .trim()
        .trim_start_matches("<!--")
        .trim_start_matches("//<![CDATA[")
        .trim_start_matches("<![CDATA[")
        .trim_end_matches("-->")
        .trim_end_matches("]]>")
        .trim_end_matches("//")
        .trim()
        .trim_end_matches(';');
    serde_json::from_str(text)
        .or_else(|_| serde_json::from_str(&escape_control_characters(text)))
        .ok()
}

/// Many sites leave raw line breaks inside JSON strings, which JSON forbids.
fn escape_control_characters(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let (mut in_string, mut escaped) = (false, false);
    for c in text.chars() {
        match c {
            '\n' if in_string => out.push_str("\\n"),
            c if in_string && c.is_control() => out.push(' '),
            c => out.push(c),
        }
        if escaped {
            escaped = false;
        } else if c == '\\' {
            escaped = in_string;
        } else if c == '"' {
            in_string = !in_string;
        }
    }
    out
}

fn is_type(value: &Value, wanted: &str) -> bool {
    let matches = |v: &Value| {
        v.as_str()
            .is_some_and(|s| s.rsplit(['/', ':', '#']).next() == Some(wanted))
    };
    match &value["@type"] {
        Value::Array(types) => types.iter().any(matches),
        other => matches(other),
    }
}

fn collect_recipes(value: &Value, out: &mut Vec<Recipe>) {
    match value {
        Value::Array(items) => items.iter().for_each(|item| collect_recipes(item, out)),
        Value::Object(fields) => {
            if is_type(value, "Recipe") {
                out.push(recipe_from_json(value));
            }
            fields
                .values()
                .for_each(|field| collect_recipes(field, out));
        }
        _ => {}
    }
}

fn recipe_from_json(data: &Value) -> Recipe {
    let ingredients = match &data["recipeIngredient"] {
        Value::Null => &data["ingredients"],
        found => found,
    };
    Recipe {
        title: first_text(&data["name"]).unwrap_or_default(),
        image_url: image(&data["image"]),
        servings: servings(&data["recipeYield"]),
        total_time: total_time(data),
        ingredients: one_section(all_lines(ingredients)),
        steps: sections_from_json(&data["recipeInstructions"]),
        found_by: "recipe data (JSON-LD)",
        ..Recipe::default()
    }
}

/// `image` is a link, an object with a link, or a list of either.
fn image(value: &Value) -> Option<String> {
    match value {
        Value::String(link) => Some(link.trim().to_owned()).filter(|link| !link.is_empty()),
        Value::Array(items) => items.iter().find_map(image),
        Value::Object(_) => image(&value["url"]).or_else(|| image(&value["contentUrl"])),
        _ => None,
    }
}

fn first_text(value: &Value) -> Option<String> {
    match value {
        Value::Array(items) => items.iter().find_map(first_text),
        Value::String(text) => lines(text).into_iter().next(),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn all_lines(value: &Value) -> Vec<String> {
    match value {
        Value::Array(items) => items.iter().flat_map(all_lines).collect(),
        Value::String(text) => lines(text),
        Value::Object(_) => match &value["text"] {
            Value::Null => all_lines(&value["name"]),
            text => all_lines(text),
        },
        _ => Vec::new(),
    }
}

/// `recipeYield` is often `["4", "4 servings"]`; the longer one reads better.
fn servings(value: &Value) -> Option<String> {
    let text = match value {
        Value::Array(items) => items.iter().filter_map(first_text).max_by_key(String::len),
        other => first_text(other),
    }?;
    if text.chars().all(|c| c.is_ascii_digit()) {
        return (text != "0").then(|| format!("Serves {text}"));
    }
    Some(text)
}

fn total_time(data: &Value) -> Option<String> {
    let minutes = |key: &str| first_text(&data[key]).and_then(|text| duration_minutes(&text));
    let total = minutes("totalTime")
        .filter(|m| *m > 0)
        .or_else(|| Some(minutes("prepTime").unwrap_or(0) + minutes("cookTime").unwrap_or(0)))?;
    time_text(total)
}

pub fn time_text(minutes: u32) -> Option<String> {
    match (minutes / 60, minutes % 60) {
        (0, 0) => None,
        (0, m) => Some(format!("{m} min")),
        (h, 0) => Some(format!("{h} hr")),
        (h, m) => Some(format!("{h} hr {m} min")),
    }
}

/// Reads "1 hr 5 min" or "3 hours 10 minutes". `None` for anything else, such
/// as "overnight" or "30 min plus chilling".
pub fn minutes_in(text: &str) -> Option<u32> {
    static PART: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(\d{1,4})\s*(days?|d|hours?|hrs?|h|minutes?|mins?|m)\b\.?").unwrap()
    });
    let rest = PART.replace_all(text, "");
    if !rest.chars().all(|c| c.is_whitespace() || c == ',') {
        return None;
    }
    let total = PART.captures_iter(text).filter_map(|part| {
        let count: u32 = part[1].parse().ok()?;
        Some(match part[2].to_lowercase().as_bytes()[0] {
            b'd' => count * 1440,
            b'h' => count * 60,
            _ => count,
        })
    });
    Some(total.sum()).filter(|total| *total > 0)
}

/// Reads an ISO 8601 duration such as `PT1H30M`.
fn duration_minutes(text: &str) -> Option<u32> {
    static DURATION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^P(?:0+Y)?(?:0+M)?(?:(\d{1,4})D)?(?:T(?:(\d{1,4})H)?(?:(\d{1,6})M)?(?:[\d.]+S)?)?$",
        )
        .unwrap()
    });
    let parts = DURATION.captures(text.trim())?;
    let part = |i| {
        parts
            .get(i)
            .and_then(|m| m.as_str().parse::<u32>().ok())
            .unwrap_or(0)
    };
    Some(part(1) * 1440 + part(2) * 60 + part(3))
}

fn sections_from_json(value: &Value) -> Vec<Section> {
    let mut sections = Vec::new();
    add_steps(value, &mut sections);
    sections.retain(|section| !section.items.is_empty());
    sections
}

fn add_steps(value: &Value, sections: &mut Vec<Section>) {
    match value {
        Value::Array(items) => {
            for item in items {
                add_steps(item, sections);
            }
        }
        Value::Object(_) => {
            let children = &value["itemListElement"];
            if is_type(value, "HowToSection") {
                sections.push(Section {
                    name: first_text(&value["name"]),
                    items: Vec::new(),
                });
                add_steps(children, sections);
                // Steps after this section must not land under its heading.
                sections.push(Section::default());
            } else if value["text"].is_string() {
                push_steps(all_lines(&value["text"]), sections);
            } else if !children.is_null() {
                add_steps(children, sections);
            } else {
                push_steps(all_lines(&value["name"]), sections);
            }
        }
        other => push_steps(all_lines(other), sections),
    }
}

fn push_steps(found: Vec<String>, sections: &mut Vec<Section>) {
    if sections.is_empty() {
        sections.push(Section::default());
    }
    let items = &mut sections.last_mut().expect("just added").items;
    items.extend(found.iter().filter_map(|line| without_number(line)));
}

// ---- Microdata and microformats ----

fn from_microdata(page: &Html) -> Option<Recipe> {
    let root = page
        .select(&css(
            "[itemtype*='schema.org/Recipe' i], .h-recipe, .hrecipe",
        ))
        .next()?;
    let ingredients = root
        .select(&css(
            "[itemprop='recipeIngredient'], [itemprop='ingredients'], .p-ingredient, .ingredient",
        ))
        .filter_map(|element| {
            let text = clean(&visible_text(element));
            (!text.is_empty()).then_some(text)
        })
        .collect();
    let mut steps = Vec::new();
    for element in root.select(&css(
        "[itemprop='recipeInstructions'], .e-instructions, .instructions",
    )) {
        let nested = element
            .ancestors()
            .filter_map(ElementRef::wrap)
            .any(|parent| matches!(parent.attr("itemprop"), Some("recipeInstructions")));
        if !nested {
            push_steps(lines(&element.inner_html()), &mut steps);
        }
    }
    let field = |selector: &str| {
        root.select(&css(selector)).find_map(|element| {
            let text = element.attr("content").map(str::to_owned);
            Some(clean(&text.unwrap_or_else(|| visible_text(element)))).filter(|t| !t.is_empty())
        })
    };
    Some(Recipe {
        title: root
            .select(&css("[itemprop='name'], .p-name, .fn"))
            // The author has a name too, inside an item of its own.
            .find(|element| {
                element
                    .ancestors()
                    .filter_map(ElementRef::wrap)
                    .find(|parent| parent.attr("itemscope").is_some())
                    .is_none_or(|parent| parent.id() == root.id())
            })
            .map(|element| clean(&visible_text(element)))
            .unwrap_or_default(),
        servings: field("[itemprop='recipeYield'], .p-yield, .yield")
            .and_then(|text| servings(&Value::String(text))),
        total_time: None,
        ingredients: one_section(ingredients),
        steps,
        found_by: "recipe data (microdata)",
        ..Recipe::default()
    })
    .filter(|recipe| !recipe.ingredients.is_empty() || !recipe.steps.is_empty())
}

// ---- Headings ----

fn from_headings(page: &Html) -> Option<Recipe> {
    static INGREDIENTS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^(the |recipe )?ingredients?( list)?\b").unwrap());
    static STEPS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^((the|recipe|cooking|baking|step[- ]by[- ]step) )?(instructions?|directions?|method|preparation|steps|how to make)\b").unwrap()
    });
    #[derive(Clone, Copy, PartialEq)]
    enum Part {
        Ingredients,
        Steps,
    }

    let mut ingredients: Vec<Section> = Vec::new();
    let mut steps: Vec<Section> = Vec::new();
    // Steps written as paragraphs, used when there is no list of steps.
    let mut paragraphs: Vec<Section> = Vec::new();
    // The part being read, and the level of the heading that started it.
    let mut current: Option<(Part, u8)> = None;

    for element in page.select(&css("h1,h2,h3,h4,h5,h6,li,p,strong,b")) {
        let tag = element.value().name();
        let inside = |names: &[&str]| {
            element
                .ancestors()
                .filter_map(ElementRef::wrap)
                .any(|parent| names.contains(&parent.value().name()))
        };
        if inside(&["nav", "footer", "aside", "form"]) {
            continue;
        }
        let text = clean(&visible_text(element));
        if text.is_empty() {
            continue;
        }
        let level = match tag.as_bytes() {
            [b'h', n] => n - b'0',
            // Bold text on its own line acts as a small heading.
            _ if matches!(tag, "strong" | "b") => {
                let alone = element
                    .parent()
                    .and_then(ElementRef::wrap)
                    .is_some_and(|parent| clean(&visible_text(parent)) == text);
                if !alone || inside(&["h1", "h2", "h3", "h4", "h5", "h6", "li"]) {
                    continue;
                }
                7
            }
            _ => {
                match current {
                    Some(_) if inside(&["li"]) => {}
                    Some((Part::Ingredients, _)) if tag == "li" => add_item(&mut ingredients, text),
                    Some((Part::Steps, _)) if tag == "li" => {
                        push_steps(vec![text], &mut steps);
                    }
                    // A bold-only paragraph is a heading, handled just above.
                    Some((Part::Steps, _)) if text.len() > 20 => {
                        push_steps(vec![text], &mut paragraphs);
                    }
                    _ => {}
                }
                continue;
            }
        };

        let starts = if text.len() > 60 {
            None
        } else if INGREDIENTS.is_match(&text) {
            Some(Part::Ingredients)
        } else if STEPS.is_match(&text) {
            Some(Part::Steps)
        } else {
            None
        };
        match (starts, current) {
            (Some(part), _) => {
                // A second list, usually a repeat inside a recipe card.
                let already = match part {
                    Part::Ingredients => count(&ingredients) > 1,
                    Part::Steps => count(&steps) > 0,
                };
                current = (!already).then_some((part, level));
            }
            (None, Some((part, started))) if level > started => {
                let section = Section {
                    name: Some(text.trim_end_matches(':').into()),
                    items: Vec::new(),
                };
                match part {
                    Part::Ingredients => ingredients.push(section),
                    Part::Steps => {
                        steps.push(section.clone());
                        paragraphs.push(section);
                    }
                }
            }
            (None, _) => current = None,
        }
    }

    if count(&steps) == 0 {
        steps = paragraphs;
    }
    ingredients.retain(|section| !section.items.is_empty());
    steps.retain(|section| !section.items.is_empty());
    // One half alone is too weak a sign that this is a recipe.
    (count(&ingredients) >= 2 && count(&steps) >= 1).then(|| Recipe {
        title: page_title(page).unwrap_or_default(),
        ingredients,
        steps,
        found_by: "page headings (best guess)",
        ..Recipe::default()
    })
}

// ---- Shared helpers ----

fn css(selector: &str) -> Selector {
    Selector::parse(selector).expect("selectors in this file are valid")
}

fn count(sections: &[Section]) -> usize {
    sections.iter().map(|section| section.items.len()).sum()
}

fn one_section(items: Vec<String>) -> Vec<Section> {
    if items.is_empty() {
        return Vec::new();
    }
    vec![Section { name: None, items }]
}

fn add_item(sections: &mut Vec<Section>, item: String) {
    if sections.is_empty() {
        sections.push(Section::default());
    }
    sections.last_mut().expect("just added").items.push(item);
}

fn page_title(page: &Html) -> Option<String> {
    let (h1, og_title, title) = (css("h1"), css("meta[property='og:title']"), css("title"));
    let heading = page.select(&h1).map(visible_text);
    let shared = page
        .select(&og_title)
        .filter_map(|meta| meta.attr("content").map(str::to_owned));
    let tab = page.select(&title).map(visible_text);
    heading
        .chain(shared)
        .chain(tab)
        .map(|text| clean(&text))
        .find(|text| !text.is_empty())
}

fn visible_text(element: ElementRef) -> String {
    text_with_breaks(element, " ")
}

/// An element's text, with `gap` wherever a block or line break starts.
fn text_with_breaks(element: ElementRef, gap: &str) -> String {
    let mut out = String::new();
    for node in element.descendants() {
        match node.value() {
            Node::Text(text) => {
                let hidden = node
                    .parent()
                    .and_then(|parent| parent.value().as_element())
                    .is_some_and(|parent| matches!(parent.name(), "script" | "style" | "noscript"));
                if !hidden {
                    out.extend(
                        text.chars()
                            .map(|c| if c.is_whitespace() { ' ' } else { c }),
                    );
                }
            }
            Node::Element(tag)
                if matches!(
                    tag.name(),
                    "br" | "p"
                        | "li"
                        | "div"
                        | "ol"
                        | "ul"
                        | "tr"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                ) =>
            {
                out.push_str(gap);
            }
            _ => {}
        }
    }
    out
}

/// Splits text that may contain HTML into clean, non-empty lines.
fn lines(text: &str) -> Vec<String> {
    static BLOCK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)<(br|p|li|div|ol|ul|h[1-6])\b").unwrap());
    static ENTITY: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"&(#\d+|#x[0-9a-fA-F]+|[a-zA-Z]+);").unwrap());

    let mut text = text.to_owned();
    // Twice, because some sites encode the text and then encode it again.
    for _ in 0..2 {
        if !text.contains('<') && !ENTITY.is_match(&text) {
            break;
        }
        text = if BLOCK.is_match(&text) {
            text_with_breaks(Html::parse_fragment(&text).root_element(), "\n")
        } else {
            // No block tags, so line breaks in the text itself carry meaning.
            text.lines()
                .map(|line| visible_text(Html::parse_fragment(line).root_element()))
                .collect::<Vec<_>>()
                .join("\n")
        };
    }
    text.lines()
        .map(clean)
        .filter(|line| !line.is_empty())
        .collect()
}

/// Collapses whitespace and drops bullet or checkbox characters at the start.
fn clean(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_start_matches(['•', '▢', '☐', '□', '◻', '·', ' '])
        .to_owned()
}

/// Drops a leading "1." or "Step 1:", since the page numbers steps itself.
fn without_number(line: &str) -> Option<String> {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:(?i:step)\s*\d{1,2}\s*[:.)–-]?|\d{1,2}\s*[.)])(?:\s+|$)").unwrap()
    });
    let rest = NUMBER.replace(line, "");
    (!rest.is_empty()).then(|| rest.into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn json_page(json: &str) -> String {
        format!("<html><h1>Page</h1><script type=\"application/ld+json\">{json}</script></html>")
    }

    fn items(sections: &[Section]) -> Vec<&str> {
        sections
            .iter()
            .flat_map(|s| s.items.iter().map(String::as_str))
            .collect()
    }

    #[test]
    fn times_are_read() {
        for (text, minutes) in [
            ("5 minutes", Some(5)),
            ("3 hours 10 minutes", Some(190)),
            ("1 hr 5 min", Some(65)),
            ("1 day", Some(1440)),
            ("overnight", None),
            ("30 min plus chilling", None),
            ("", None),
        ] {
            assert_eq!(minutes_in(text), minutes, "{text}");
        }
        assert_eq!(time_text(65).as_deref(), Some("1 hr 5 min"));
    }

    #[test]
    fn sections_survive_editing() {
        let section = |name: Option<&str>, items: &[&str]| Section {
            name: name.map(str::to_owned),
            items: items.iter().map(|item| item.to_string()).collect(),
        };
        let sections = vec![
            section(None, &["#10 can beans", "Salt"]),
            section(Some("Sauce"), &["Tomatoes"]),
            section(None, &["Basil"]),
        ];
        for gap in ["\n", "\n\n"] {
            assert_eq!(
                Section::from_text(&Section::to_text(&sections, gap)),
                sections
            );
        }
        assert_eq!(
            Section::from_text("Mix.\r\n\r\nBake.\r\n"),
            [section(None, &["Mix.", "Bake."])]
        );
    }

    #[test]
    fn reads_a_recipe_inside_a_graph() {
        let recipe = extract(&json_page(
            r#"{"@context":"https://schema.org","@graph":[
                {"@type":"WebPage","name":"Blog"},
                {"@type":["Recipe","NewsArticle"],"name":"Mac &amp; Cheese",
                 "image":[{"@type":"ImageObject","url":"/mac.jpg"}],
                 "recipeYield":["4","4 servings"],"totalTime":"PT1H5M",
                 "recipeIngredient":["1/2 cup milk","<b>200 g</b> pasta"],
                 "recipeInstructions":[
                   {"@type":"HowToStep","name":"Boil","text":"1. Boil the pasta."},
                   {"@type":"HowToStep","text":"Add 1.5 cups &#8211; stir."}]}]}"#,
        ))
        .unwrap();
        assert_eq!(recipe.title, "Mac & Cheese");
        assert_eq!(recipe.image_url.as_deref(), Some("/mac.jpg"));
        assert_eq!(recipe.servings.as_deref(), Some("4 servings"));
        assert_eq!(recipe.total_time.as_deref(), Some("1 hr 5 min"));
        assert_eq!(items(&recipe.ingredients), ["1/2 cup milk", "200 g pasta"]);
        assert_eq!(
            items(&recipe.steps),
            ["Boil the pasta.", "Add 1.5 cups – stir."]
        );
    }

    #[test]
    fn keeps_named_sections() {
        let recipe = extract(&json_page(
            r#"[{"@type":"Recipe","name":"Tacos","recipeIngredient":["Tortillas"],
                "recipeInstructions":[
                  {"@type":"HowToSection","name":"Filling","itemListElement":[{"@type":"HowToStep","text":"Fry."}]},
                  {"@type":"HowToStep","text":"Serve."}]}]"#,
        ))
        .unwrap();
        assert_eq!(recipe.steps.len(), 2);
        assert_eq!(recipe.steps[0].name.as_deref(), Some("Filling"));
        assert_eq!(
            recipe.steps[1],
            Section {
                name: None,
                items: vec!["Serve.".into()]
            }
        );
    }

    #[test]
    fn instructions_can_be_one_string() {
        let steps = |value: &str| {
            let json = format!(
                r#"{{"@type":"Recipe","name":"X","recipeIngredient":["a"],"recipeInstructions":{value}}}"#
            );
            extract(&json_page(&json))
                .unwrap()
                .steps
                .iter()
                .flat_map(|s| s.items.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            steps(r#""<ol><li>Mix\nwell.</li><li>Bake.</li></ol>""#),
            ["Mix well.", "Bake."]
        );
        assert_eq!(steps(r#""Mix.\n\nBake.""#), ["Mix.", "Bake."]);
        assert_eq!(
            steps(r#""&lt;p&gt;Mix.&lt;/p&gt;&lt;p&gt;Bake.&lt;/p&gt;""#),
            ["Mix.", "Bake."]
        );
        assert_eq!(
            steps(r#"["Step 1: Mix.","Step 2","Bake <30 min."]"#),
            ["Mix.", "Bake <30 min."]
        );
        // A raw line break inside a string is invalid JSON, but common.
        assert_eq!(steps("\"Mix.\nBake.\""), ["Mix.", "Bake."]);
    }

    #[test]
    fn picks_the_main_recipe_over_related_ones() {
        let recipe = extract(&json_page(
            r#"[{"@type":"Recipe","name":"Related"},
                {"@type":"Recipe","name":"Main","recipeIngredient":["a","b"],"recipeInstructions":"Mix."}]"#,
        ))
        .unwrap();
        assert_eq!(recipe.title, "Main");
    }

    #[test]
    fn reads_microdata() {
        let recipe = extract(
            r#"<div itemscope itemtype="http://schema.org/Recipe">
                 <span itemprop="author" itemscope><b itemprop="name">Someone</b></span>
                 <h2 itemprop="name">Soup</h2><meta itemprop="recipeYield" content="6">
                 <ul><li itemprop="recipeIngredient">2 leeks</li><li itemprop="recipeIngredient">Stock</li></ul>
                 <div itemprop="recipeInstructions"><p>Chop.</p><p>Simmer.</p></div></div>"#,
        )
        .unwrap();
        assert_eq!(
            (recipe.title.as_str(), recipe.servings.as_deref()),
            ("Soup", Some("Serves 6"))
        );
        assert_eq!(items(&recipe.ingredients), ["2 leeks", "Stock"]);
        assert_eq!(items(&recipe.steps), ["Chop.", "Simmer."]);
    }

    #[test]
    fn falls_back_to_headings() {
        let recipe = extract(
            r#"<nav><ul><li>Home</li></ul></nav><h1>Grandma’s Cake</h1><p>A long story.</p>
               <h2>Ingredients</h2><ul><li>2 eggs</li><li>Flour</li></ul>
               <h3>For the icing:</h3><ul><li>Sugar</li></ul>
               <h2>Directions</h2><ol><li>Mix.</li><li>Bake.</li></ol>
               <h2>You may also like</h2><ul><li>Pie</li></ul>"#,
        )
        .unwrap();
        assert_eq!(recipe.title, "Grandma’s Cake");
        assert_eq!(items(&recipe.ingredients), ["2 eggs", "Flour", "Sugar"]);
        assert_eq!(recipe.ingredients[1].name.as_deref(), Some("For the icing"));
        assert_eq!(items(&recipe.steps), ["Mix.", "Bake."]);
    }

    #[test]
    fn bold_headings_and_paragraph_steps_work() {
        let recipe = extract(
            r#"<h1>Dip</h1><p><strong>Ingredients:</strong></p><ul><li>Beans</li><li>Lime</li></ul>
               <p><strong>Method</strong></p><p>Blend the beans with lime juice.</p><p>Season and serve it cold.</p>"#,
        )
        .unwrap();
        assert_eq!(items(&recipe.ingredients), ["Beans", "Lime"]);
        assert_eq!(
            items(&recipe.steps),
            [
                "Blend the beans with lime juice.",
                "Season and serve it cold."
            ]
        );
    }

    #[test]
    fn missing_steps_are_filled_from_the_page() {
        let page = json_page(
            r#"{"@type":"Recipe","name":"Rice","recipeIngredient":["Rice","Water"]}"#,
        ) + "<h2>Ingredients</h2><ul><li>Rice</li><li>Water</li></ul><h2>Method</h2><ol><li>Boil.</li></ol>";
        let recipe = extract(&page).unwrap();
        assert_eq!(
            (recipe.title.as_str(), items(&recipe.steps)),
            ("Rice", vec!["Boil."])
        );
    }

    #[test]
    fn ordinary_pages_have_no_recipe() {
        assert_eq!(
            extract(
                "<h1>News</h1><p>Hello</p><h2>Steps</h2><p>We took steps to improve things.</p>"
            ),
            None
        );
        assert_eq!(extract(""), None);
    }
}
