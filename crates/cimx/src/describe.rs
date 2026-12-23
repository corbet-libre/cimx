//! Describing pictures: one model call per picture (one per stack), within the daily meter, the description in the
//! picture's description field and the whole record in its key-value metadata (`cimx.describe`).
//!
//! Two seams, as declared data (`[describe]` in the declaration): a picture's category is an optional input (its
//! first top folder tag, or the one the keeper's free steps would give it, or the declared classifier's sure verdict)
//! and an optional output (a profile field of kind `category`). The category's profile says whether the picture reaches the paid model at all, the
//! prompt, the answer's fields, and the templates of the description and of a name; what it leaves out is the
//! built-in default (the measured prompt p1). The order of work does not depend on the category: newest taken first.
//! A person's description is never overwritten: only an empty one, a camera's or app's placeholder, or exactly the
//! text this machinery wrote last (by its hash) is replaced.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;

use base64::Engine;
use chrono::{Datelike, NaiveDateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::declaration::{Declaration, Endpoint, FieldKind, NameRules, Profile};
use crate::meter::Meter;

pub const PROMPT: &str = "p1";
pub const MODEL: &str = "@cf/google/gemma-4-26b-a4b-it";
pub const METADATA_KEY: &str = "cimx.describe";
/// Units per input and per output token (the provider's price list for the model).
const INPUT_UNITS: f64 = 9091.0 / 1_000_000.0;
const OUTPUT_UNITS: f64 = 27273.0 / 1_000_000.0;
/// The tokens a picture is billed as, whatever its size (measured: about 270).
const PICTURE_TOKENS: f64 = 300.0;
const DENIED: [&str; 7] = ["photo", "picture", "image", "screenshot", "unknown", "untitled", "misc"];
const PLACEHOLDERS: [&str; 3] = ["screenshot", "sony dsc", "olympus digital camera"];

/// The built-in prompt (p1); `{language}` is replaced by the declared language.
pub const DEFAULT_PROMPT: &str = "You describe one picture from a private photo library so that it can be found by search and given a short file name.
You receive facts the gallery already knows: date, season, place, names of people, camera, and text read in the picture. Trust them. Never invent names, places or dates that are neither given nor plainly visible.
Answer with JSON only, in {language}:
- caption: one or two plain sentences, at most 200 characters, saying what is shown and where. Use a person's name only if it is listed under \"people named\"; otherwise say \"a man\", \"two children\" and so on.
- setting: one lowercase word for the kind of place shown (for example lake, mountains, street, kitchen, office, restaurant, beach, garden, browser, chat).
- subject: one or two lowercase words for the main subject (for example sunset, birthday, cat, pizza, train, invoice, map). Plain letters a-z only, no dates, never the words photo, picture, image or screenshot.
- keywords: 3 to 8 lowercase words or two-word phrases: objects, activity, scene, light, mood. No dates, no names.
- medium: one lowercase word for what the picture is (for example photo, screenshot, scan, drawing, render, meme).
- people: the number of people clearly visible (0 if none).";
/// The built-in description template.
pub const DEFAULT_DESCRIPTION: &str = "{caption}\nKeywords: {keywords}.";

/// The built-in fields (those of p1).
pub fn default_fields() -> BTreeMap<String, FieldKind> {
    [("caption", FieldKind::Text), ("setting", FieldKind::Word), ("subject", FieldKind::Words), ("keywords", FieldKind::Phrases), ("medium", FieldKind::Word), ("people", FieldKind::Count)]
        .into_iter()
        .map(|(name, kind)| (name.to_owned(), kind))
        .collect()
}

/// A profile with every part it left out taken from the built-in default.
#[derive(Debug, Clone, PartialEq)]
pub struct Resolved {
    pub model: bool,
    pub prompt: String,
    pub fields: BTreeMap<String, FieldKind>,
    pub description: String,
    pub name: Vec<Vec<String>>,
    pub text_only_from: Option<usize>,
    pub max_tokens: u32,
    /// The closed lists of the fields of kind `level`: the names the kind's folders show, by field (the model answers
    /// with a name; `level_tags` turns it back into the tag).
    pub levels: BTreeMap<String, Vec<String>>,
}

/// The profile of a category with its closed lists (the folder names of the kind each `level` field answers from).
pub fn resolve_for(declaration: &Declaration, category: &str) -> Resolved {
    let mut resolved = resolve(&declaration.describe.profile(category), &declaration.describe.language);
    resolved.levels = resolved
        .fields
        .iter()
        .filter(|(_, kind)| **kind == FieldKind::Level)
        .filter_map(|(field, _)| {
            declaration.kinds.get(field.strip_prefix(crate::declaration::LEVEL_PREFIX)?).map(|kind| (field.clone(), kind.tags.iter().map(|tag| kind.shown(tag).to_owned()).collect()))
        })
        .collect();
    resolved
}

pub fn resolve(profile: &Profile, language: &str) -> Resolved {
    Resolved {
        model: profile.model,
        prompt: profile.prompt.clone().unwrap_or_else(|| DEFAULT_PROMPT.to_owned()).replace("{language}", language),
        fields: profile.fields.clone().unwrap_or_else(default_fields),
        description: profile.description.clone().unwrap_or_else(|| DEFAULT_DESCRIPTION.to_owned()),
        name: profile.name.clone(),
        text_only_from: profile.text_only_from,
        max_tokens: profile.max_tokens,
        levels: BTreeMap::new(),
    }
}

/// The first free classifying rule that matches a picture, by its file name and camera.
pub fn classify_rule<'a>(declaration: &'a Declaration, file_name: &str, camera: Option<&str>) -> Option<&'a crate::declaration::ClassifyRule> {
    let name = file_name.to_lowercase();
    declaration.describe.classify.iter().find(|rule| {
        rule.camera.is_none_or(|wanted| wanted == camera.is_some())
            && rule.prefix.as_deref().is_none_or(|prefix| name.starts_with(&prefix.to_lowercase()))
            && rule.name.as_deref().is_none_or(|part| name.contains(&part.to_lowercase()))
    })
}

/// The category a picture comes with, from the free steps: the owner's own top folder tag (the first in the
/// declaration's order), else the first declared metadata rule that matches, and whether that rule is `soft` (the
/// classifier may overrule it). `None`: only the classifier can settle it (without one declared, such a picture is
/// described with the `unknown` category's profile).
pub fn category_rule(declaration: &Declaration, tags: &BTreeSet<String>, file_name: &str, camera: Option<&str>) -> Option<(String, bool)> {
    if let Some(tag) = declaration.folders.iter().map(|folder| folder.tag()).find(|tag| tags.contains(*tag)) {
        return Some((tag.to_owned(), false));
    }
    classify_rule(declaration, file_name, camera).map(|rule| (rule.category.clone(), rule.soft))
}

/// The category a picture comes with, from the free steps (see [`category_rule`]).
pub fn category_of(declaration: &Declaration, tags: &BTreeSet<String>, file_name: &str, camera: Option<&str>) -> Option<String> {
    category_rule(declaration, tags, file_name, camera).map(|(category, _)| category)
}

/// The level tags an answer gives: for each field of kind `level`, the tag of the answered value (named as its folder
/// shows it) when it is in the kind's closed list, else the kind's catch-all.
pub fn level_tags(declaration: &Declaration, profile: &Resolved, answer: Option<&Answer>) -> Vec<String> {
    let Some(answer) = answer else { return Vec::new() };
    profile
        .levels
        .keys()
        .filter_map(|field| {
            let value = answer.get(field).and_then(Value::as_str).map(|text| text.trim().to_lowercase()).unwrap_or_default();
            let kind = declaration.kinds.get(field.strip_prefix(crate::declaration::LEVEL_PREFIX)?)?;
            // The name the folder shows, or the tag itself; anything else is the catch-all.
            kind.tag_shown_as(&value).map(str::to_owned).or_else(|| kind.tags.contains(&value).then_some(value)).or_else(|| kind.catchall.clone())
        })
        .collect()
}

/// A city as a name part: cut before a connector word (`frankfurt am main` -> `frankfurt`, `bad vilbel` stays).
pub fn city_part(city: &str, rules: &NameRules) -> String {
    let lower = city.to_lowercase();
    let words: Vec<&str> = lower.split_whitespace().take_while(|word| !rules.connectors.iter().any(|connector| connector == word)).collect();
    words.join(" ")
}

/// The parts a name can be composed from: the answer's fields (a list as its words) and the Gallery's facts.
pub fn parts_of(answer: &Answer, facts: &Facts, people_named: &[String], rules: &NameRules) -> BTreeMap<String, String> {
    let mut parts: BTreeMap<String, String> = answer
        .iter()
        .filter_map(|(name, value)| {
            let text = match value {
                Value::String(text) => text.trim().to_lowercase(),
                Value::Array(items) => items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(" ").to_lowercase(),
                _ => return None,
            };
            // A field the model answered "none" is not known.
            (!text.is_empty() && text != "none").then(|| (name.clone(), text))
        })
        .collect();
    if let Some(city) = facts.place.first().map(|city| city_part(city, rules)).filter(|city| !city.is_empty()) {
        parts.insert("city".to_owned(), city);
    }
    if !people_named.is_empty() {
        parts.insert("people_named".to_owned(), people_named.join(" ").to_lowercase());
    }
    parts
}

/// A word as it may stand in a file name: lowercase ASCII. German umlauts and `ß` are written out (`ü` -> `ue`), other
/// accents are stripped, anything else outside a to z and 0 to 9 is left out. Names only: descriptions keep the text.
pub fn ascii(word: &str) -> String {
    const ACCENTS: [(&str, char); 19] = [
        ("àáâãåāăą", 'a'), ("çćĉċč", 'c'), ("ďđ", 'd'), ("èéêëēĕėęě", 'e'), ("ĝğġģ", 'g'), ("ĥħ", 'h'), ("ìíîïĩīĭįı", 'i'), ("ĵ", 'j'),
        ("ķ", 'k'), ("ĺļľŀł", 'l'), ("ñńņňŉ", 'n'), ("òóôõōŏőø", 'o'), ("ŕŗř", 'r'), ("śŝşš", 's'), ("ţťŧ", 't'), ("ùúûũūŭůűų", 'u'),
        ("ŵ", 'w'), ("ýÿŷ", 'y'), ("źżž", 'z'),
    ];
    let mut out = String::new();
    for character in word.to_lowercase().chars() {
        match character {
            'a'..='z' | '0'..='9' => out.push(character),
            'ä' | 'æ' => out.push_str("ae"),
            'ö' | 'œ' => out.push_str("oe"),
            'ü' => out.push_str("ue"),
            'ß' => out.push_str("ss"),
            'þ' => out.push_str("th"),
            other => out.extend(ACCENTS.iter().find(|(letters, _)| letters.contains(other)).map(|(_, plain)| *plain)),
        }
    }
    out
}

/// A word's stem, enough to tell `kittens` and `kitten` are one word: a plural or verb ending taken off.
pub fn stem(word: &str) -> String {
    let long = |base: &str| base.len() >= 3;
    if let Some(base) = word.strip_suffix("ies").filter(|base| long(base)) {
        return format!("{base}y");
    }
    for ending in ["ing", "ed"] {
        if let Some(base) = word.strip_suffix(ending).filter(|base| long(base)) {
            return base.to_owned();
        }
    }
    if let Some(base) = word.strip_suffix("es").filter(|base| long(base) && ["s", "x", "z", "ch", "sh"].iter().any(|end| base.ends_with(end))) {
        return base.to_owned();
    }
    match word.strip_suffix('s').filter(|base| long(base) && !base.ends_with('s')) {
        Some(base) => base.to_owned(),
        None => word.to_owned(),
    }
}

/// The words of a text as stems, for the check that a name word was really said.
fn stems_of(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|character: char| !character.is_alphanumeric()).map(ascii).filter(|word| !word.is_empty()).map(|word| stem(&word))
}

/// What a name is checked against: the stems of the same answer's caption and keywords (a name word must occur there,
/// else it is dropped: that keeps garbage tokens out without a dictionary), the keywords in order (to fill a name that
/// came out too short), the category (a part that only repeats it says nothing), and the parts that are free text
/// (printed titles: their words are not cut to `part_words`). An empty vocabulary checks nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Context {
    pub vocabulary: BTreeSet<String>,
    pub keywords: Vec<String>,
    pub category: String,
    pub free_text: BTreeSet<String>,
}

impl Context {
    pub fn of(answer: Option<&Answer>, fields: &BTreeMap<String, FieldKind>, category: &str) -> Context {
        let text = |name: &str| match answer.and_then(|answer| answer.get(name)) {
            Some(Value::String(text)) => vec![text.clone()],
            Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
            _ => Vec::new(),
        };
        let keywords = text("keywords");
        let vocabulary = text("caption").iter().chain(&keywords).flat_map(|text| stems_of(text).collect::<Vec<_>>()).collect();
        let free_text = fields.iter().filter(|(_, kind)| **kind == FieldKind::Text).map(|(name, _)| name.clone()).collect();
        Context { vocabulary, keywords, category: category.to_owned(), free_text }
    }
}

/// A name composed from stored parts: each slot takes the first of its parts that gives a word; a part may be several
/// words, at most `part_words` of them (a free text part, a printed title, is not cut), and the name has at most
/// `max_words`. Words are lowercase ASCII joined by `_` (a hyphen splits words, unless the word is declared
/// hyphenated). Left out: dropped words, words with a digit, a word not said in the answer's caption or keywords (the
/// Gallery's facts and the free text parts excepted), a word whose stem is already in the name, and the category's own word. A name shorter
/// than `least_words` is filled from the keywords. `None` when nothing is known.
pub fn compose(parts: &BTreeMap<String, String>, slots: &[Vec<String>], rules: &NameRules, context: &Context) -> Option<String> {
    let category = stem(&ascii(&context.category));
    let mut words: Vec<String> = Vec::new();
    let mut stems: Vec<String> = Vec::new();
    // Whether a word may join the name; it joins if so.
    let mut take = |raw: &str, checked: bool, words: &mut Vec<String>| -> bool {
        let lower = raw.to_lowercase();
        let word = if rules.hyphenated.contains(&lower) { lower.split('-').map(ascii).collect::<Vec<_>>().join("-") } else { ascii(&lower) };
        let root = stem(&word.replace('-', ""));
        let repeated = stems.iter().any(|known| *known == root || (known.len().min(root.len()) >= 4 && (known.starts_with(&root) || root.starts_with(known.as_str()))));
        // No digits in a name: a number only ever tells a stack's members apart, and a date is a folder level.
        if word.is_empty()
            || word.chars().any(|character| character.is_ascii_digit())
            || rules.drop.contains(&word)
            || root == category
            || repeated
            || (checked && !context.vocabulary.is_empty() && !context.vocabulary.contains(&root))
        {
            return false;
        }
        words.push(word);
        stems.push(root);
        true
    };
    let split = |text: &str| -> Vec<String> {
        text.split_whitespace()
            .flat_map(|word| if rules.hyphenated.contains(&word.to_lowercase()) { vec![word.to_owned()] } else { word.split('-').map(str::to_owned).collect() })
            .collect()
    };
    for slot in slots {
        for part in slot {
            let Some(text) = parts.get(part) else { continue };
            // The Gallery's facts and the printed text (a free text part, as printed) are not checked against the answer's
            // own words: a caption in English rarely repeats a title printed in another language.
            let checked = !crate::declaration::FACT_PARTS.contains(&part.as_str()) && !context.free_text.contains(part);
            let limit = if context.free_text.contains(part) { rules.max_words } else { rules.part_words };
            let mut taken = 0;
            for word in split(text) {
                if taken == limit {
                    break;
                }
                if take(&word, checked, &mut words) {
                    taken += 1;
                }
            }
            if taken > 0 {
                break; // the slot is filled; else its next part is tried
            }
        }
    }
    for keyword in context.keywords.clone() {
        if words.len() >= rules.least_words.min(rules.max_words) {
            break;
        }
        for word in split(&keyword) {
            if words.len() < rules.least_words {
                take(&word, true, &mut words);
            }
        }
    }
    words.truncate(rules.max_words);
    (!words.is_empty()).then(|| words.join("_"))
}

/// What the Gallery knows of a picture, handed to the model so it need not guess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts {
    pub taken: NaiveDateTime,
    pub place: Vec<String>,
    pub camera: Option<String>,
    pub text: String,
}

fn season(month: u32) -> &'static str {
    match month {
        3..=5 => "spring",
        6..=8 => "summer",
        9..=11 => "autumn",
        _ => "winter",
    }
}

impl Facts {
    pub fn lines(&self) -> String {
        let month = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"]
            [self.taken.month0() as usize];
        let text: String = self.text.chars().take(400).collect();
        format!(
            "taken: {month} {}, {}\nplace: {}\npeople named: none\ncamera: {}\ntext read in the picture: {}",
            self.taken.year(),
            season(self.taken.month()),
            if self.place.is_empty() { "unknown".to_owned() } else { self.place.join(", ") },
            self.camera.as_deref().unwrap_or("unknown"),
            if text.is_empty() { "none".to_owned() } else { text }
        )
    }
}

fn schema(fields: &BTreeMap<String, FieldKind>, categories: &[String], levels: &BTreeMap<String, Vec<String>>) -> Value {
    let properties: serde_json::Map<String, Value> = fields
        .iter()
        .map(|(name, kind)| {
            let rule = match kind {
                FieldKind::Text => json!({"type":"string","maxLength":240}),
                FieldKind::Word => json!({"type":"string","pattern":"^[a-z]{2,20}$"}),
                FieldKind::Words => json!({"type":"string","pattern":"^[a-z]{2,20}( [a-z]{2,20})?$"}),
                FieldKind::Phrases => json!({"type":"array","minItems":3,"maxItems":8,"items":{"type":"string","maxLength":30}}),
                FieldKind::Count => json!({"type":"integer","minimum":0,"maximum":99}),
                FieldKind::Category => json!({"type":"string","enum": categories}),
                FieldKind::Level => json!({"type":"string","enum": levels.get(name).cloned().unwrap_or_default()}),
            };
            (name.clone(), rule)
        })
        .collect();
    json!({"type":"object","additionalProperties":false,"required": fields.keys().collect::<Vec<_>>(),"properties": properties})
}

/// The request body. The retry (`strict = false`) asks for plain JSON at temperature 0: the one failure seen came from
/// the strict schema mode.
pub fn request(profile: &Resolved, categories: &[String], facts: &Facts, picture: Option<&[u8]>, strict: bool) -> Value {
    let mut content = vec![json!({"type":"text","text": format!("Facts the gallery already knows:\n{}", facts.lines())})];
    if let Some(bytes) = picture {
        let data = base64::engine::general_purpose::STANDARD.encode(bytes);
        content.push(json!({"type":"image_url","image_url":{"url": format!("data:image/jpeg;base64,{data}")}}));
    }
    let format = if strict {
        json!({"type":"json_schema","json_schema":{"name":"description","schema": schema(&profile.fields, categories, &profile.levels),"strict":true}})
    } else {
        json!({"type":"json_object"})
    };
    // A closed list is part of the question, written from the kind's tags, so it is declared once.
    let mut prompt = profile.prompt.clone();
    for (field, values) in &profile.levels {
        prompt.push_str(&format!("\nThe answer for {field} is exactly one of: {}.", values.join(", ")));
    }
    json!({
        "messages": [{"role":"system","content": prompt}, {"role":"user","content": content}],
        "response_format": format,
        "chat_template_kwargs": {"enable_thinking": false},
        "max_completion_tokens": profile.max_tokens,
        "temperature": if strict { 0.2 } else { 0.0 },
    })
}

/// The long edge of the picture sent: the provider bills a fixed picture budget whatever the size (measured), so the
/// smallest size that answers as well (512) keeps the transfer small.
pub const EDGE: u32 = 512;

/// The Gallery's preview shrunk to `edge` pixels on its long edge, as JPEG.
pub fn shrink(preview: &[u8], edge: u32) -> anyhow::Result<Vec<u8>> {
    let picture = image::load_from_memory(preview)?;
    let small = if picture.width().max(picture.height()) > edge { picture.resize(edge, edge, image::imageops::FilterType::Triangle) } else { picture };
    let mut out = std::io::Cursor::new(Vec::new());
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80).encode_image(&small.to_rgb8())?;
    Ok(out.into_inner())
}

/// The Gallery's preview of a picture, shrunk; `None` while the Gallery has made none yet (a new upload): the picture
/// waits for a later pass rather than ending this one.
async fn preview(client: &immich_api::Client, id: &str, edge: u32) -> Option<Vec<u8>> {
    let bytes = client.thumbnail(id, immich_api::ThumbnailSize::Preview).await.ok()?.0;
    shrink(&bytes, edge).ok()
}

/// The worst case of a call, reserved before it is made.
pub fn estimate(profile: &Resolved, facts: &Facts, picture: bool) -> f64 {
    let characters = (profile.prompt.len() + facts.lines().len()) as f64;
    (characters / 3.0 + if picture { PICTURE_TOKENS } else { 0.0 }) * INPUT_UNITS + f64::from(profile.max_tokens) * OUTPUT_UNITS
}

/// The model's answer: its fields by name.
pub type Answer = serde_json::Map<String, Value>;

fn word(text: &str) -> bool {
    (2..=20).contains(&text.len()) && text.chars().all(|character| character.is_ascii_lowercase())
}

/// The answer of a provider response, and the units it cost; an answer that hit the cap, is no JSON or breaks a
/// field's kind is an error (worth the one retry).
pub fn check(response: &Value, profile: &Resolved, categories: &[String]) -> (Result<Answer, String>, f64) {
    let result = response.get("result").unwrap_or(response);
    let usage = &result["usage"];
    let (input, output) = (usage["prompt_tokens"].as_f64().unwrap_or(0.0), usage["completion_tokens"].as_f64().unwrap_or(0.0));
    let units = usage["neurons"].as_f64().unwrap_or(input * INPUT_UNITS + output * OUTPUT_UNITS);
    let answer = (|| {
        if output >= f64::from(profile.max_tokens) {
            return Err("the answer ran to the cap".to_owned());
        }
        let content = result["choices"][0]["message"]["content"].as_str().ok_or("no answer text")?;
        let answer: Answer = serde_json::from_str(content.trim()).map_err(|error| format!("not the answer's JSON: {error}"))?;
        for (name, kind) in &profile.fields {
            let value = answer.get(name).ok_or_else(|| format!("no field {name}"))?;
            let items = || value.as_array().map(|items| items.iter().map(|item| item.as_str().unwrap_or_default().to_owned()).collect::<Vec<_>>());
            let fits = match kind {
                FieldKind::Text => value.as_str().is_some_and(|text| !text.trim().is_empty() && text.len() <= 240),
                FieldKind::Word => value.as_str().is_some_and(word),
                // Name words, one or two plain words separated by a space (a list, as older answers have it, too);
                // never a word that says nothing (photo, image, unknown, ...).
                FieldKind::Words => value
                    .as_str()
                    .map(|text| text.split(' ').map(str::to_owned).collect::<Vec<_>>())
                    .or_else(items)
                    .is_some_and(|items| (1..=2).contains(&items.len()) && items.iter().all(|item| word(item) && !DENIED.contains(&item.as_str()))),
                FieldKind::Phrases => items().is_some_and(|items| (3..=8).contains(&items.len()) && items.iter().all(|item| !item.is_empty() && item.len() <= 30)),
                FieldKind::Count => value.as_u64().is_some_and(|count| count <= 99),
                FieldKind::Category => value.as_str().is_some_and(|text| categories.iter().any(|category| category == text)),
                // Any word passes: an answer outside the closed list becomes the kind's catch-all when it is applied.
                FieldKind::Level => value.as_str().is_some_and(|text| !text.trim().is_empty()),
            };
            if !fits {
                return Err(format!("the field {name} breaks its kind"));
            }
        }
        Ok(answer)
    })();
    (answer, units)
}

/// A template filled from an answer: `{field}`; a list is joined with ", ".
pub fn render(template: &str, answer: &Answer) -> String {
    let mut out = template.to_owned();
    for (name, value) in answer {
        let text = match value {
            Value::String(text) => text.trim().to_owned(),
            Value::Array(items) => items.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", "),
            other => other.to_string(),
        };
        out = out.replace(&format!("{{{name}}}"), &text);
    }
    out
}

/// A stable short hash of a text (FNV-1a, 64 bits), to know our own text again.
pub fn hash(text: &str) -> String {
    let mut value: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in text.bytes() {
        value ^= u64::from(byte);
        value = value.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{value:016x}")
}

/// Whether the description may be replaced: empty, a placeholder, or exactly the text we wrote last.
pub fn may_write(current: Option<&str>, ours: Option<&str>) -> bool {
    match current.map(str::trim).filter(|text| !text.is_empty()) {
        None => true,
        Some(text) => PLACEHOLDERS.contains(&text.to_lowercase().as_str()) || ours.is_some_and(|ours| ours == hash(text)),
    }
}

/// The record kept in the picture's key-value metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Record {
    pub v: u32,
    pub prompt: String,
    pub model: String,
    /// The category the picture came with (the seam's input).
    pub category: String,
    /// Where it came from: `tag`, `rule` (the keeper's free steps) or `classifier`.
    #[serde(default)]
    pub category_from: String,
    /// The classifier's probability, where it settled the category.
    #[serde(default)]
    pub category_p: Option<f64>,
    /// The category the answer gave, where its profile asks for one (the seam's output).
    pub category_found: Option<String>,
    pub text_only: bool,
    pub facts: String,
    pub answer: Option<Answer>,
    /// The parts a name is composed from: kept, so every name can be composed again without a model call.
    pub parts: BTreeMap<String, String>,
    /// The name composed from the parts by the category's profile (renaming is a later step).
    pub name: Option<String>,
    pub wrote: Option<String>,
    pub from: Option<String>,
    pub status: String,
    pub attempts: u32,
    pub neurons: f64,
    pub at: String,
}

/// The hosted provider: its account and token.
pub struct Provider {
    pub account: String,
    pub token: String,
}

/// The endpoints a run may use, in the declared order. The hosted one (the default) is under the daily meter.
pub struct Endpoints {
    pub order: Vec<Endpoint>,
    pub local: Option<crate::declaration::Local>,
    pub workers: Option<Provider>,
}

impl Endpoints {
    /// The first declared endpoint that is configured.
    pub fn first(&self) -> Option<Endpoint> {
        self.order.iter().copied().find(|endpoint| match endpoint {
            Endpoint::Local => self.local.is_some(),
            Endpoint::Workers => self.workers.is_some(),
        })
    }

    async fn call(&self, endpoint: Endpoint, body: &Value) -> anyhow::Result<Value> {
        self.call_model(endpoint, MODEL, body).await
    }

    /// A call to a model: the local endpoint answers with its own; the hosted one is asked for `model`.
    async fn call_model(&self, endpoint: Endpoint, model: &str, body: &Value) -> anyhow::Result<Value> {
        let http = reqwest::Client::builder().timeout(std::time::Duration::from_secs(60)).build()?;
        let request = match (endpoint, &self.local, &self.workers) {
            (Endpoint::Local, Some(local), _) => {
                // A call that fails or hangs (cut at 60 s) is tried once more.
                let mut body = body.clone();
                body["model"] = json!(local.model);
                return match http.post(&local.url).json(&body).send().await.and_then(reqwest::Response::error_for_status) {
                    Ok(answer) => Ok(answer.json().await?),
                    Err(_) => Ok(http.post(&local.url).json(&body).send().await?.error_for_status()?.json().await?),
                };
            }
            (Endpoint::Workers, _, Some(workers)) => {
                http.post(format!("https://api.cloudflare.com/client/v4/accounts/{}/ai/run/{model}", workers.account)).bearer_auth(&workers.token).json(body)
            }
            _ => anyhow::bail!("the endpoint {endpoint:?} is not configured"),
        };
        // A call that fails or hangs (cut at 60 s) is tried once more.
        let again = request.try_clone();
        match request.send().await.and_then(reqwest::Response::error_for_status) {
            Ok(answer) => Ok(answer.json().await?),
            Err(error) => match again {
                Some(again) => Ok(again.send().await?.error_for_status()?.json().await?),
                None => Err(error.into()),
            },
        }
    }
}

/// What a run does: plan only (no model call, no write), preview (the declared endpoints under the meter, nothing
/// written to the Gallery), or apply (the declared endpoints, results written).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Plan,
    Preview,
    Apply,
}

/// One picture of a run: planned (dry run), not sent (its profile keeps it from the model), previewed, or done.
#[derive(Debug, Clone, Serialize)]
pub struct Item {
    pub id: String,
    pub category: String,
    /// The category came from a free step (`tag`, `rule`), or from the classifier.
    pub category_from: String,
    /// The classifier's verdict, where it was asked: its best category, sure or not, and the probability.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub classifier: Option<(String, f64)>,
    /// The endpoint a real run would use first.
    pub endpoint: Option<Endpoint>,
    pub text_only: bool,
    pub estimate: f64,
    pub members: usize,
    pub status: String,
    pub neurons: f64,
    /// With a model's answer: the description written (or that would be), the name's parts and the name.
    pub description: Option<String>,
    pub parts: BTreeMap<String, String>,
    pub name: Option<String>,
    pub seconds: f64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Run {
    pub items: Vec<Item>,
    pub waiting: usize,
    pub used_today: f64,
    pub ceiling: f64,
}

fn done_file(state: &Path) -> std::path::PathBuf {
    state.join("described.json")
}

/// A picture renamed for real has a new id: what was kept under the old one now belongs to the new one.
pub fn renamed(state: &Path, old_id: &str, new_id: &str) -> std::io::Result<()> {
    let mut done = described(state);
    if done.remove(old_id) {
        done.insert(new_id.to_owned());
        crate::drive::write_durably(&done_file(state), &serde_json::to_vec(&done).map_err(std::io::Error::other)?)?;
    }
    Ok(())
}

/// The pictures this machinery described, as kept in the state folder.
pub fn described(state: &Path) -> BTreeSet<String> {
    std::fs::read(done_file(state)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

/// Which pictures a run takes: up to `limit`, newest taken first; with `spread` in turn from each category, so a sample
/// shows every category there is; with `ids`, exactly those, in that order (a sample chosen beforehand).
#[derive(Debug, Clone, Default)]
pub struct Selection {
    pub limit: usize,
    pub spread: bool,
    pub ids: Vec<String>,
}

/// Describe the selected pictures within the meter. In `Plan` mode it reads the Gallery and plans, and makes no call
/// and writes nothing. A picture no free step settles goes to the declared classifier first; one it is not sure of is
/// not described and waits (`needs-classifier`).
pub async fn run(client: &immich_api::Client, declaration: &Declaration, state: &Path, selection: &Selection, endpoints: &Endpoints, mode: Mode) -> anyhow::Result<Run> {
    let settings = &declaration.describe;
    let limit = selection.limit;
    let meter = Meter::new(state, f64::from(settings.neurons_per_day));
    let library = crate::gallery::read_library(client, declaration.media, true).await?;
    // The tags the keeper's free steps (source albums, the owner's albums, the rules) would give: a picture the keeper
    // has not reached yet is categorised as it will be.
    let mut verdicts = crate::classify::verdicts(state);
    let keeper = crate::keep::plan_with(declaration, &library, &verdicts, settings.classifier.is_some());
    let question = settings.classifier.as_ref().map(|classifier| hash(&crate::classify::question(classifier).to_string()));
    let mut done = described(state);
    // One description per stack: its primary's; the members share it.
    let mut members: HashMap<String, Vec<String>> = HashMap::new();
    let mut not_primary: BTreeSet<String> = BTreeSet::new();
    for stack in client.stacks(None).await? {
        let others: Vec<String> = stack.assets.iter().map(|asset| asset.id.clone()).filter(|id| *id != stack.primary_asset_id).collect();
        not_primary.extend(others.iter().cloned());
        members.insert(stack.primary_asset_id.clone(), others);
    }
    let everything = client.search_all_assets(&immich_api::AssetQuery::default(), 1000).await?;
    let by_id: HashMap<String, immich_api::Asset> = everything.iter().map(|asset| (asset.id.clone(), asset.clone())).collect();
    let mut stills: Vec<immich_api::Asset> = everything
        .into_iter()
        .filter(|asset| {
            asset.kind == declaration.media.kind()
                && !asset.is_trashed
                && matches!(asset.visibility, immich_api::Visibility::Timeline | immich_api::Visibility::Archive)
                && !not_primary.contains(&asset.id)
                && !done.contains(&asset.id)
        })
        .collect();
    stills.sort_by(|left, right| right.local_date_time.cmp(&left.local_date_time).then_with(|| left.id.cmp(&right.id)));
    let mut run = Run { waiting: stills.len(), used_today: meter.used_today(), ceiling: meter.ceiling(), items: Vec::new() };
    let mut planned = run.used_today;
    let tags_of = |id: &str| {
        let mut tags = library.pictures.get(id).map(|picture| picture.tags.clone()).unwrap_or_default();
        tags.extend(keeper.tag.iter().filter(|(_, ids)| ids.contains(id)).map(|(tag, _)| tag.clone()));
        tags
    };
    let rule_of = |asset: &immich_api::Asset| category_rule(declaration, &tags_of(&asset.id), &asset.original_file_name, crate::gallery::camera_of(asset).as_deref());
    // With a classifier, a picture a soft rule names is asked about: the classifier may overrule the rule.
    let soft_of = |asset: &immich_api::Asset| rule_of(asset).filter(|(_, soft)| *soft && settings.classifier.is_some()).map(|(category, _)| category);
    let found_of = |asset: &immich_api::Asset| if soft_of(asset).is_some() { None } else { rule_of(asset).map(|(category, _)| category) };
    let chosen: Vec<immich_api::Asset> = if !selection.ids.is_empty() {
        selection.ids.iter().filter_map(|id| by_id.get(id).cloned()).collect()
    } else if selection.spread {
        let mut by_category: BTreeMap<String, std::collections::VecDeque<immich_api::Asset>> = BTreeMap::new();
        for asset in stills {
            by_category.entry(found_of(&asset).unwrap_or_else(|| "unknown".to_owned())).or_default().push_back(asset);
        }
        let mut chosen = Vec::new();
        while chosen.len() < limit && by_category.values().any(|queue| !queue.is_empty()) {
            for queue in by_category.values_mut() {
                if chosen.len() < limit {
                    chosen.extend(queue.pop_front());
                }
            }
        }
        chosen
    } else {
        stills.into_iter().take(limit).collect()
    };
    for asset in chosen {
        let tags = library.pictures.get(&asset.id).map(|picture| picture.tags.clone()).unwrap_or_default();
        let camera = crate::gallery::camera_of(&asset);
        let found = found_of(&asset);
        let soft = soft_of(&asset);
        let mut category_from = match &found {
            Some(category) if tags.contains(category) => "tag",
            Some(_) => "rule",
            None => "classifier",
        };
        let mut category = found.clone().unwrap_or_else(|| "unknown".to_owned());
        let mut item = Item {
            id: asset.id.clone(),
            category: category.clone(),
            category_from: category_from.to_owned(),
            classifier: None,
            endpoint: endpoints.first(),
            text_only: false,
            estimate: 0.0,
            members: members.get(&asset.id).map_or(0, Vec::len),
            status: "planned".to_owned(),
            neurons: 0.0,
            description: None,
            parts: BTreeMap::new(),
            name: None,
            seconds: 0.0,
        };
        // A picture the classifier already left unsettled waits without another read of the Gallery.
        if let (None, Some(question)) = (&found, &question) {
            if let Some(verdict) = verdicts.get(&asset.id).filter(|verdict| verdict.question == *question) {
                if soft.is_none() && crate::classify::settles(verdict, declaration, crate::keep::received(declaration, &library, &asset.id)).is_none() {
                    item.classifier = Some((verdict.category.clone(), verdict.probability));
                    item.status = if verdict.settled { "received-no-place" } else { "needs-classifier" }.to_owned();
                    item.category = "unsettled".to_owned();
                    run.items.push(item);
                    continue;
                }
            }
        }
        // A category kept from the paid model needs neither the text read in the picture nor a call: videos, say, until a
        // profile for them is declared.
        if !settings.profile(found.as_deref().unwrap_or("unknown")).model && (found.is_some() || settings.classifier.is_none()) {
            item.status = "not-sent".to_owned();
            run.items.push(item);
            continue;
        }
        let text: Vec<String> = client.asset_ocr(&asset.id).await.unwrap_or_default().into_iter().map(|read| read.text).collect();
        let facts = Facts {
            taken: asset.local_date_time,
            place: [asset.city.clone(), asset.country.clone()].into_iter().flatten().collect(),
            camera,
            text: text.join(" "),
        };
        let mut category_p = None;
        if let (None, Some(classifier), Some(question)) = (&found, &settings.classifier, &question) {
            let known = verdicts.get(&asset.id).filter(|verdict| verdict.question == *question).cloned();
            let state_text = format!("{}\nfile name: {}", facts.lines(), asset.original_file_name);
            let verdict = match known {
                Some(verdict) => Some(verdict),
                None if mode == Mode::Plan || endpoints.workers.is_none() => {
                    // Not asked yet: a plan counts the question's cost and describes nothing for it.
                    let units = crate::classify::estimate(classifier, &state_text, crate::classify::picture_tokens(classifier.edge, classifier.edge));
                    item.estimate = units;
                    item.status = if mode == Mode::Plan { "planned-classifier".to_owned() } else { "needs-classifier".to_owned() };
                    if mode == Mode::Plan {
                        if planned + units > run.ceiling {
                            break;
                        }
                        planned += units;
                    }
                    item.category = "unsettled".to_owned();
                    run.items.push(item);
                    continue;
                }
                None => {
                    let Some(small) = preview(client, &asset.id, classifier.edge).await else {
                        item.status = "no-preview".to_owned();
                        run.items.push(item);
                        continue;
                    };
                    let size = image::load_from_memory(&small).map(|picture| (picture.width(), picture.height())).unwrap_or((classifier.edge, classifier.edge));
                    let units = crate::classify::estimate(classifier, &state_text, crate::classify::picture_tokens(size.0, size.1));
                    let Some(reservation) = meter.reserve(&format!("{}-classify-{}", asset.id, Utc::now().timestamp_nanos_opt().unwrap_or_default()), units)? else {
                        break; // the meter is full for today
                    };
                    let started = std::time::Instant::now();
                    let called = endpoints.call_model(Endpoint::Workers, crate::classify::MODEL, &crate::classify::request(classifier, &state_text, Some(&small))).await;
                    item.seconds += started.elapsed().as_secs_f64();
                    let (verdict, spent) = match called {
                        Ok(response) => crate::classify::check(&response, classifier),
                        Err(error) => (Err(error.to_string()), units),
                    };
                    meter.settle(&reservation, spent)?;
                    item.neurons += spent;
                    match verdict {
                        Ok(verdict) => {
                            verdicts.insert(asset.id.clone(), verdict.clone());
                            crate::classify::keep(state, &verdicts)?;
                            Some(verdict)
                        }
                        Err(error) => {
                            item.status = format!("classifier-failed: {error}");
                            item.category = "unsettled".to_owned();
                            run.items.push(item);
                            continue;
                        }
                    }
                }
            };
            if let Some(verdict) = verdict {
                item.classifier = Some((verdict.category.clone(), verdict.probability));
                let settled = crate::classify::settles(&verdict, declaration, crate::keep::received(declaration, &library, &asset.id));
                if let (None, Some(rule_category)) = (&settled, &soft) {
                    // The classifier is not sure: the soft rule stands, and the picture is described as that category.
                    category = rule_category.clone();
                    category_from = "rule";
                    item.category = category.clone();
                } else if let Some(settled) = settled {
                    category = settled;
                    category_p = Some(verdict.probability);
                    item.category = category.clone();
                } else {
                    // Never guessed, and a received picture never among our own: it waits, and the hunt lists it.
                    item.status = if verdict.settled { "received-no-place" } else { "needs-classifier" }.to_owned();
                    item.category = "unsettled".to_owned();
                    run.items.push(item);
                    continue;
                }
                if category_p.is_some() && mode == Mode::Apply {
                    // The category is the top folder's tag, given to the picture and its stack's members; the keeper
                    // completes the levels it can read.
                    let mut plan = crate::layout::Plan::default();
                    let ids = plan.tag.entry(category.clone()).or_default();
                    ids.insert(asset.id.clone());
                    ids.extend(members.get(&asset.id).into_iter().flatten().cloned());
                    crate::gallery::add_tags(client, &plan).await?;
                }
            }
        }
        let profile = resolve_for(declaration, &category);
        if !profile.model {
            item.status = "not-sent".to_owned();
            run.items.push(item);
            continue;
        }
        item.text_only = profile.text_only_from.is_some_and(|least| facts.text.chars().count() >= least);
        item.estimate += estimate(&profile, &facts, !item.text_only);
        if mode == Mode::Plan {
            if item.endpoint == Some(Endpoint::Workers) && planned + item.estimate > run.ceiling {
                break;
            }
            if item.endpoint == Some(Endpoint::Workers) {
                planned += item.estimate;
            }
            run.items.push(item);
            continue;
        }
        let picture = if item.text_only {
            None
        } else {
            match preview(client, &asset.id, EDGE).await {
                Some(picture) => Some(picture),
                None => {
                    item.status = "no-preview".to_owned();
                    run.items.push(item);
                    continue;
                }
            }
        };
        let mut record = Record {
            v: 1,
            prompt: PROMPT.to_owned(),
            model: MODEL.to_owned(),
            category,
            category_from: category_from.to_owned(),
            category_p,
            category_found: None,
            text_only: item.text_only,
            facts: hash(&facts.lines()),
            answer: None,
            parts: BTreeMap::new(),
            name: None,
            wrote: None,
            from: None,
            status: "failed".to_owned(),
            attempts: 0,
            neurons: 0.0,
            at: Utc::now().to_rfc3339(),
        };
        // The declared endpoints in order; one that does not answer hands over to the next.
        let started = std::time::Instant::now();
        'endpoints: for endpoint in endpoints.order.iter().copied() {
            for strict in [true, false] {
                let reservation = match endpoint {
                    Endpoint::Workers if endpoints.workers.is_some() => match meter.reserve(&format!("{}-{}-{}", asset.id, record.attempts, Utc::now().timestamp_nanos_opt().unwrap_or_default()), item.estimate)? {
                        Some(reservation) => Some(reservation),
                        None => break 'endpoints,
                    },
                    Endpoint::Local if endpoints.local.is_some() => None,
                    _ => continue 'endpoints,
                };
                record.attempts += 1;
                let body = request(&profile, &settings.categories, &facts, picture.as_deref(), strict);
                let called = endpoints.call(endpoint, &body).await;
                let reached = called.is_ok();
                let (answer, units) = match called {
                    Ok(response) => check(&response, &profile, &settings.categories),
                    Err(error) => (Err(error.to_string()), if reservation.is_some() { item.estimate } else { 0.0 }),
                };
                if let Some(reservation) = &reservation {
                    meter.settle(reservation, units)?;
                    record.neurons += units;
                }
                if let Ok(answer) = answer {
                    record.category_found = profile
                        .fields
                        .iter()
                        .find(|(_, kind)| **kind == FieldKind::Category)
                        .and_then(|(name, _)| answer.get(name))
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    record.parts = parts_of(&answer, &facts, &[], &settings.names);
                    record.name = compose(&record.parts, &profile.name, &settings.names, &Context::of(Some(&answer), &profile.fields, &record.category));
                    record.answer = Some(answer);
                    record.status = "ok".to_owned();
                    break 'endpoints;
                }
                if !reached {
                    continue 'endpoints;
                }
            }
        }
        // The classifier's time and units, where it was asked, stay counted.
        item.seconds += started.elapsed().as_secs_f64();
        item.neurons += record.neurons;
        item.description = record.answer.as_ref().map(|answer| render(&profile.description, answer));
        item.parts = record.parts.clone();
        item.name = record.name.clone();
        if mode == Mode::Preview {
            item.status = match (record.status.as_str(), record.attempts) {
                ("ok", _) => "previewed".to_owned(),
                (_, 0) => "meter-full".to_owned(),
                (status, _) => status.to_owned(),
            };
            run.items.push(item);
            continue;
        }
        if record.attempts == 0 {
            break; // the meter is full for today
        }
        imbibe(client, &asset, &profile, &mut record, members.get(&asset.id).map(Vec::as_slice).unwrap_or_default()).await?;
        // The closed-list answers are level tags (an answer outside the list, the catch-all): the keeper then takes
        // the catch-all it gave while the picture waited off again, where a specific value arrived.
        let levels = level_tags(declaration, &profile, record.answer.as_ref());
        if !levels.is_empty() {
            let plan = level_plan(declaration, &library, levels, &asset.id, members.get(&asset.id));
            crate::gallery::add_tags(client, &plan).await?;
        }
        done.insert(asset.id.clone());
        crate::drive::write_durably(&done_file(state), &serde_json::to_vec(&done)?)?;
        item.status = record.status.clone();
        run.items.push(item);
    }
    Ok(run)
}

/// The question of a levels-only pass: no caption, no keywords, no name; only the closed lists.
pub const LEVELS_PROMPT: &str = "You place one picture from a private photo library on closed lists. Look at the picture and the facts, and answer with a JSON object that has exactly the fields asked, each one of the words listed for it. Nothing else.";

/// The answer of a levels-only call is a few short words.
pub const LEVELS_MAX_TOKENS: u32 = 48;

fn levels_file(state: &Path) -> std::path::PathBuf {
    state.join("levels.json")
}

/// The pictures a levels-only pass has answered for, as kept in the state folder (an answer outside the list is the
/// catch-all, and the picture is not asked again).
pub fn levelled(state: &Path) -> BTreeSet<String> {
    std::fs::read(levels_file(state)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

/// The profile of a levels-only question: the `missing` level fields of `profile`, and nothing else.
pub fn levels_profile(profile: &Resolved, missing: &[String]) -> Resolved {
    Resolved {
        model: true,
        prompt: LEVELS_PROMPT.to_owned(),
        fields: missing.iter().map(|field| (field.clone(), FieldKind::Level)).collect(),
        description: String::new(),
        name: Vec::new(),
        text_only_from: profile.text_only_from,
        max_tokens: LEVELS_MAX_TOKENS,
        levels: profile.levels.iter().filter(|(field, _)| missing.contains(field)).map(|(field, values)| (field.clone(), values.clone())).collect(),
    }
}

/// The level fields of `category`'s profile that a picture with `tags` still lacks: no value of the kind but its
/// catch-all, in a top folder that shows the kind.
pub fn missing_levels(declaration: &Declaration, profile: &Resolved, folder: &crate::declaration::TopFolder, tags: &BTreeSet<String>) -> Vec<String> {
    profile
        .levels
        .keys()
        .filter(|field| {
            let Some(kind_name) = field.strip_prefix(crate::declaration::LEVEL_PREFIX) else { return false };
            let Some(kind) = declaration.kinds.get(kind_name) else { return false };
            folder.levels.iter().any(|level| level == kind_name) && !tags.iter().any(|tag| kind.tags.contains(tag) && kind.catchall.as_ref() != Some(tag))
        })
        .cloned()
        .collect()
}

/// Ask only for the level values a described picture lacks, from the closed lists (the same meter, ceiling and
/// endpoints as a description; the picture's record and the ledger of described pictures are not touched). A picture
/// answered for goes into its own ledger, `levels.json`, whatever the answer was: an answer outside the list is the
/// catch-all and the picture waits no more. In `Plan` mode no call is made and nothing is written; a run takes up to
/// `limit` pictures, newest taken first.
pub async fn levels_run(client: &immich_api::Client, declaration: &Declaration, state: &Path, limit: usize, endpoints: &Endpoints, mode: Mode) -> anyhow::Result<Run> {
    let settings = &declaration.describe;
    let meter = Meter::new(state, f64::from(settings.neurons_per_day));
    let library = crate::gallery::read_library(client, declaration.media, true).await?;
    let described = described(state);
    let mut asked = levelled(state);
    let mut members: HashMap<String, Vec<String>> = HashMap::new();
    for stack in client.stacks(None).await? {
        members.insert(stack.primary_asset_id.clone(), stack.assets.iter().map(|asset| asset.id.clone()).filter(|id| *id != stack.primary_asset_id).collect());
    }
    let mut waiting: Vec<(&crate::layout::Picture, &crate::declaration::TopFolder, Resolved, Vec<String>)> = Vec::new();
    for id in described.iter().filter(|id| !asked.contains(*id)) {
        let Some(picture) = library.pictures.get(id) else { continue };
        let Some(folder) = declaration.folders.iter().find(|folder| picture.tags.contains(folder.tag())) else { continue };
        let profile = resolve_for(declaration, folder.tag());
        let missing = if profile.model { missing_levels(declaration, &profile, folder, &picture.tags) } else { Vec::new() };
        if !missing.is_empty() {
            waiting.push((picture, folder, profile, missing));
        }
    }
    waiting.sort_by(|left, right| right.0.asset.local_capture_time.cmp(&left.0.asset.local_capture_time).then_with(|| left.0.asset.id.cmp(&right.0.asset.id)));
    let mut run = Run { waiting: waiting.len(), used_today: meter.used_today(), ceiling: meter.ceiling(), items: Vec::new() };
    let mut planned = run.used_today;
    for (picture, folder, profile, missing) in waiting.into_iter().take(limit) {
        let Ok(asset) = client.asset(&picture.asset.id).await else { continue };
        let asset = &asset;
        let text: Vec<String> = client.asset_ocr(&asset.id).await.unwrap_or_default().into_iter().map(|read| read.text).collect();
        let facts = Facts {
            taken: asset.local_date_time,
            place: [asset.city.clone(), asset.country.clone()].into_iter().flatten().collect(),
            camera: crate::gallery::camera_of(asset),
            text: text.join(" "),
        };
        let asking = levels_profile(&profile, &missing);
        let text_only = asking.text_only_from.is_some_and(|least| facts.text.chars().count() >= least);
        let mut item = Item {
            id: asset.id.clone(),
            category: folder.tag().to_owned(),
            category_from: "tag".to_owned(),
            classifier: None,
            endpoint: endpoints.first(),
            text_only,
            estimate: estimate(&asking, &facts, !text_only),
            members: members.get(&asset.id).map_or(0, Vec::len),
            status: "planned".to_owned(),
            neurons: 0.0,
            description: None,
            parts: BTreeMap::new(),
            name: None,
            seconds: 0.0,
        };
        if mode == Mode::Plan {
            if item.endpoint == Some(Endpoint::Workers) {
                if planned + item.estimate > run.ceiling {
                    break;
                }
                planned += item.estimate;
            }
            run.items.push(item);
            continue;
        }
        let shot = if text_only {
            None
        } else {
            match preview(client, &asset.id, EDGE).await {
                Some(shot) => Some(shot),
                None => {
                    item.status = "no-preview".to_owned();
                    run.items.push(item);
                    continue;
                }
            }
        };
        let started = std::time::Instant::now();
        let mut answered: Option<Answer> = None;
        let mut attempts = 0;
        'endpoints: for endpoint in endpoints.order.iter().copied() {
            for strict in [true, false] {
                let reservation = match endpoint {
                    Endpoint::Workers if endpoints.workers.is_some() => match meter.reserve(&format!("{}-levels-{attempts}-{}", asset.id, Utc::now().timestamp_nanos_opt().unwrap_or_default()), item.estimate)? {
                        Some(reservation) => Some(reservation),
                        None => break 'endpoints,
                    },
                    Endpoint::Local if endpoints.local.is_some() => None,
                    _ => continue 'endpoints,
                };
                attempts += 1;
                let called = endpoints.call(endpoint, &request(&asking, &settings.categories, &facts, shot.as_deref(), strict)).await;
                let reached = called.is_ok();
                let (answer, units) = match called {
                    Ok(response) => check(&response, &asking, &settings.categories),
                    Err(error) => (Err(error.to_string()), if reservation.is_some() { item.estimate } else { 0.0 }),
                };
                if let Some(reservation) = &reservation {
                    meter.settle(reservation, units)?;
                    item.neurons += units;
                }
                if let Ok(answer) = answer {
                    answered = Some(answer);
                    break 'endpoints;
                }
                if !reached {
                    continue 'endpoints;
                }
            }
        }
        item.seconds = started.elapsed().as_secs_f64();
        if attempts == 0 {
            item.status = "meter-full".to_owned();
            run.items.push(item);
            break; // the meter is full for today
        }
        let Some(answer) = answered else {
            item.status = "failed".to_owned();
            run.items.push(item);
            continue;
        };
        let tags = level_tags(declaration, &asking, Some(&answer));
        item.status = if mode == Mode::Preview { "previewed" } else { "ok" }.to_owned();
        item.parts = tags.iter().enumerate().map(|(index, tag)| (missing[index.min(missing.len() - 1)].clone(), tag.clone())).collect();
        if mode == Mode::Apply {
            let plan = level_plan(declaration, &library, tags, &asset.id, members.get(&asset.id));
            crate::gallery::add_tags(client, &plan).await?;
            asked.insert(asset.id.clone());
            crate::drive::write_durably(&levels_file(state), &serde_json::to_vec(&asked)?)?;
        }
        run.items.push(item);
    }
    Ok(run)
}

/// The level `tags` of a model's answer, put on the picture `id` and its stack's `members`. One of them that has a
/// specific value of a tag's kind already (given by hand) keeps that one alone.
fn level_plan(declaration: &Declaration, library: &crate::layout::Library, tags: Vec<String>, id: &str, members: Option<&Vec<String>>) -> crate::layout::Plan {
    let mut plan = crate::layout::Plan::default();
    for tag in tags {
        let kind = declaration.kinds.values().find(|kind| kind.tags.contains(&tag));
        let lacks = |id: &&str| {
            !library.pictures.get(*id).zip(kind).is_some_and(|(picture, kind)| picture.tags.iter().any(|has| kind.tags.contains(has) && kind.catchall.as_ref() != Some(has)))
        };
        let ids: BTreeSet<String> = std::iter::once(id).chain(members.into_iter().flatten().map(String::as_str)).filter(lacks).map(str::to_owned).collect();
        if !ids.is_empty() {
            plan.tag.insert(tag, ids);
        }
    }
    plan
}

/// Write the description where it may be written (the picture and its stack's members) and the record of each.
async fn imbibe(client: &immich_api::Client, asset: &immich_api::Asset, profile: &Resolved, record: &mut Record, members: &[String]) -> anyhow::Result<()> {
    let text = record.answer.as_ref().map(|answer| render(&profile.description, answer));
    for id in std::iter::once(&asset.id).chain(members) {
        let current = if *id == asset.id { asset.description.clone() } else { client.asset(id).await.ok().and_then(|member| member.description) };
        let ours = client.asset_metadata_entry(id, METADATA_KEY).await.ok().and_then(|entry| entry.value["wrote"].as_str().map(str::to_owned));
        let mut own = record.clone();
        own.from = (*id != asset.id).then(|| asset.id.clone());
        if let Some(text) = &text {
            if may_write(current.as_deref(), ours.as_deref()) {
                client.update_asset(id, &immich_api::AssetChanges { description: Some(text.clone()), ..immich_api::AssetChanges::default() }).await?;
                own.wrote = Some(hash(text));
            } else {
                own.wrote = ours;
            }
        }
        client.set_asset_metadata(id, &[(METADATA_KEY.to_owned(), serde_json::to_value(&own)?)]).await?;
        if *id == asset.id {
            *record = own;
        }
    }
    Ok(())
}

/// One name the recomposition would change.
#[derive(Debug, Clone, Serialize)]
pub struct Renamed {
    pub id: String,
    pub old: Option<String>,
    pub new: Option<String>,
}

/// Compose every described picture's name again from its stored parts, by the declared profiles and name rules of
/// now: no model call. With `apply`, the new name is written into the record.
pub async fn recompose(client: &immich_api::Client, declaration: &Declaration, state: &Path, apply: bool) -> anyhow::Result<Vec<Renamed>> {
    let settings = &declaration.describe;
    let mut changed = Vec::new();
    for id in described(state) {
        let Ok(entry) = client.asset_metadata_entry(&id, METADATA_KEY).await else { continue };
        let Ok(mut record) = serde_json::from_value::<Record>(entry.value) else { continue };
        let profile = resolve_for(declaration, &record.category);
        let new = compose(&record.parts, &profile.name, &settings.names, &Context::of(record.answer.as_ref(), &profile.fields, &record.category));
        if new != record.name {
            changed.push(Renamed { id: id.clone(), old: record.name.clone(), new: new.clone() });
            if apply {
                record.name = new;
                client.set_asset_metadata(&id, &[(METADATA_KEY.to_owned(), serde_json::to_value(&record)?)]).await?;
            }
        }
    }
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn facts(text: &str) -> Facts {
        Facts {
            taken: NaiveDate::from_ymd_opt(2024, 8, 14).unwrap().and_hms_opt(18, 0, 0).unwrap(),
            place: vec!["Zug".into(), "Switzerland".into()],
            camera: Some("Apple iPhone 12".into()),
            text: text.into(),
        }
    }

    fn default_profile() -> Resolved {
        resolve(&Profile::default(), "English")
    }

    #[test]
    fn the_request_carries_the_facts_the_language_and_the_caps() {
        let profile = resolve(&Profile::default(), "German");
        let body = request(&profile, &[], &facts(""), Some(b"jpeg"), true);
        assert_eq!(body["max_completion_tokens"], 150);
        assert_eq!(body["chat_template_kwargs"]["enable_thinking"], false);
        assert_eq!(body["response_format"]["json_schema"]["schema"]["required"].as_array().unwrap().len(), 6);
        assert!(body["messages"][0]["content"].as_str().unwrap().contains("JSON only, in German"));
        let user = &body["messages"][1]["content"];
        assert!(user[0]["text"].as_str().unwrap().contains("taken: August 2024, summer\nplace: Zug, Switzerland"));
        assert_eq!(user[1]["image_url"]["url"], "data:image/jpeg;base64,anBlZw==");
        let retry = request(&default_profile(), &[], &facts("Total due"), None, false);
        assert_eq!((retry["response_format"]["type"].as_str(), retry["temperature"].as_f64()), (Some("json_object"), Some(0.0)));
        assert_eq!(retry["messages"][1]["content"].as_array().unwrap().len(), 1, "text only: no picture");
        let (with, without) = (estimate(&default_profile(), &facts(""), true), estimate(&default_profile(), &facts(""), false));
        assert!(with > without && with < 15.0, "{with} {without}");
    }

    fn response(content: &str, output: u32, neurons: Option<f64>) -> Value {
        let mut usage = json!({"prompt_tokens": 630, "completion_tokens": output});
        if let Some(neurons) = neurons {
            usage["neurons"] = json!(neurons);
        }
        json!({"result": {"choices": [{"message": {"content": content}}], "usage": usage}, "success": true})
    }

    const GOOD: &str = r#"{"caption":"A wide view of mountains above a lake in Zug.","setting":"lake","subject":["mountains","lake"],"keywords":["mountains","lake","calm water"],"medium":"photo","people":0}"#;

    #[test]
    fn answers_are_checked_against_the_profile_and_their_cost_read() {
        let profile = default_profile();
        let (answer, units) = check(&response(GOOD, 114, Some(8.84)), &profile, &[]);
        let answer = answer.unwrap();
        assert_eq!(answer["setting"], "lake");
        assert!((units - 8.84).abs() < 1e-9);
        assert_eq!(render(&profile.description, &answer), "A wide view of mountains above a lake in Zug.\nKeywords: mountains, lake, calm water.");
        let (_, computed) = check(&response(GOOD, 100, None), &profile, &[]);
        assert!((computed - (630.0 * INPUT_UNITS + 100.0 * OUTPUT_UNITS)).abs() < 1e-9, "without the provider's count, the price list's");
        assert!(check(&response(&format!("{GOOD}      "), 150, Some(11.5)), &profile, &[]).0.is_err(), "ran to the cap");
        assert!(check(&response("{\"caption\":", 50, None), &profile, &[]).0.is_err());
        assert!(check(&response(&GOOD.replace("[\"mountains\",\"lake\"]", "[\"image\"]"), 100, None), &profile, &[]).0.is_err(), "a denied name word");
    }

    #[test]
    fn a_declared_profile_brings_its_own_fields_a_category_answer_and_a_name() {
        let declaration = Declaration::parse(
            "[[folders]]\nname = \"photos\"\n[[folders]]\nname = \"screenshots\"\n[describe]\ncategories = [\"document\", \"chat\"]\n\
             [describe.profiles.screenshots]\nprompt = \"Say what this screen is, in {language}.\"\n\
             fields = { app = \"word\", kind = \"category\", summary = \"text\" }\ndescription = \"{summary}\"\nname = [[\"app\"], [\"kind\"]]\n\
             [describe.profiles.unknown]\nmodel = false\n\
             [[describe.classify]]\ncategory = \"photos\"\ncamera = true\n[[describe.classify]]\ncategory = \"renders\"\nprefix = \"ccti_\"\n",
        )
        .unwrap();
        let tags = |items: &[&str]| items.iter().map(|item| item.to_string()).collect::<BTreeSet<String>>();
        assert_eq!(category_of(&declaration, &tags(&["screenshots", "photos"]), "x.png", None).as_deref(), Some("photos"), "the owner's tag first");
        assert_eq!(category_of(&declaration, &tags(&[]), "IMG_1.HEIC", Some("Apple iPhone")).as_deref(), Some("photos"), "a free rule");
        assert_eq!(category_of(&declaration, &tags(&[]), "CCTI_cat.png", None).as_deref(), Some("renders"));
        assert_eq!(category_of(&declaration, &tags(&[]), "IMG_2.png", None), None, "left to the classifier");
        assert!(!resolve(&declaration.describe.profile("unknown"), "English").model, "a category kept from the paid model");
        let screens = resolve(&declaration.describe.profile("screenshots"), "English");
        assert_eq!(screens.prompt, "Say what this screen is, in English.");
        let body = request(&screens, &declaration.describe.categories, &facts(""), None, true);
        assert_eq!(body["response_format"]["json_schema"]["schema"]["properties"]["kind"]["enum"], json!(["document", "chat"]));
        let answer = r#"{"app":"signal","kind":"chat","summary":"A chat about dinner plans."}"#;
        let (checked, _) = check(&response(answer, 40, Some(5.0)), &screens, &declaration.describe.categories);
        let checked = checked.unwrap();
        let parts = parts_of(&checked, &facts(""), &[], &declaration.describe.names);
        assert_eq!(compose(&parts, &screens.name, &declaration.describe.names, &Context::of(Some(&checked), &screens.fields, "screenshots")).as_deref(), Some("signal_chat"));
        assert_eq!(render(&screens.description, &checked), "A chat about dinner plans.");
        assert!(check(&response(&answer.replace("\"chat\",", "\"letter\","), 40, None), &screens, &declaration.describe.categories).0.is_err(), "outside the closed list");
    }

    #[test]
    fn names_are_composed_from_stored_parts_by_declared_rules() {
        let none = Context::default();
        let rules = NameRules { hyphenated: vec!["t-shirt".into()], ..NameRules::default() };
        let map = |items: &[(&str, &str)]| items.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect::<BTreeMap<String, String>>();
        let parts = map(&[("city", &city_part("Bad Vilbel", &rules)), ("event", "dinner"), ("subject", "milky-way t-shirt"), ("setting", "indoor")]);
        let photos = vec![vec!["people_named".to_owned()], vec!["city".to_owned(), "setting".to_owned()], vec!["event".to_owned(), "subject".to_owned()]];
        assert_eq!(compose(&parts, &photos, &rules, &none).as_deref(), Some("bad_vilbel_dinner"), "place before subject; nobody named, so nobody");
        let mut named = parts.clone();
        named.insert("people_named".into(), "anna".into());
        assert_eq!(compose(&named, &photos, &rules, &none).as_deref(), Some("anna_bad_vilbel_dinner"), "a named person leads, by recomposition");
        let subject = vec![vec!["subject".to_owned()], vec!["setting".to_owned()]];
        assert_eq!(compose(&parts, &subject, &rules, &none).as_deref(), Some("milky_way"), "a hyphen splits words; two words a part");
        assert_eq!(compose(&map(&[("subject", "t-shirt print")]), &subject, &rules, &none).as_deref(), Some("t-shirt_print"), "unless the word is declared hyphenated");
        assert_eq!(city_part("Frankfurt am Main", &rules), "frankfurt");
        let chat = map(&[("source", "WhatsApp"), ("partner", "Anna")]);
        assert_eq!(compose(&chat, &[vec!["source".into()], vec!["partner".into()]], &rules, &none).as_deref(), Some("whatsapp_anna"));
        assert_eq!(compose(&BTreeMap::new(), &photos, &rules, &none), None);
        let vague = map(&[("setting", "indoor"), ("event", "unknown"), ("subject", "food can")]);
        assert_eq!(compose(&vague, &photos, &rules, &none).as_deref(), Some("food_can"), "a part with only dropped words falls through to the next");
        let printed = map(&[("occasion", "Sommerfest 2026"), ("type", "poster")]);
        assert_eq!(compose(&printed, &[vec!["occasion".into()], vec!["type".into()]], &rules, &none).as_deref(), Some("sommerfest_poster"), "no digits in a name");
    }

    fn said(caption: &str, keywords: &[&str], category: &str, free_text: &[&str]) -> Context {
        let mut answer = Answer::new();
        answer.insert("caption".into(), json!(caption));
        answer.insert("keywords".into(), json!(keywords));
        let mut fields: BTreeMap<String, FieldKind> = [("caption".to_owned(), FieldKind::Text)].into_iter().collect();
        fields.extend(free_text.iter().map(|name| (name.to_string(), FieldKind::Text)));
        Context::of(Some(&answer), &fields, category)
    }

    #[test]
    fn name_words_are_said_in_the_answer_never_glued_repeated_or_empty() {
        let rules = NameRules::default();
        let map = |items: &[(&str, &str)]| items.iter().map(|(key, value)| (key.to_string(), value.to_string())).collect::<BTreeMap<String, String>>();
        let slots = |names: &[&str]| names.iter().map(|name| vec![name.to_string()]).collect::<Vec<_>>();
        // A part is plain words: joined by `_`, never glued.
        let bowl = said("A glass bowl of salad on a kitchen counter.", &["salad", "glass bowl", "kitchen"], "photos", &[]);
        assert_eq!(compose(&map(&[("setting", "kitchen"), ("subject", "glass bowl")]), &slots(&["setting", "subject"]), &rules, &bowl).as_deref(), Some("kitchen_glass_bowl"));
        // A word the caption and keywords never say is a garbage token: dropped.
        let keys = said("The keyboard shortcuts overlay of niri, listing important hotkeys.", &["keyboard shortcuts", "hotkeys", "window manager"], "screenshots", &[]);
        assert_eq!(compose(&map(&[("source", "niri"), ("content", "importantianm hotkeys")]), &slots(&["source", "content"]), &rules, &keys).as_deref(), Some("niri_hotkeys"));
        // A stem once only, across parts.
        let none = Context::default();
        assert_eq!(compose(&map(&[("source", "unraid"), ("content", "unraids license")]), &slots(&["source", "content"]), &rules, &none).as_deref(), Some("unraid_license"));
        // The category's own word says nothing; a name too short is filled from the keywords.
        let meme = said("A cat meme about Mondays.", &["cats", "mondays", "office humour"], "memes", &[]);
        assert_eq!(compose(&map(&[("topic", "meme")]), &slots(&["topic"]), &rules, &meme).as_deref(), Some("cats_mondays"));
        let sale = said("A shop window with a sale sign.", &["sale sign", "shop window"], "chat", &[]);
        assert_eq!(compose(&map(&[("subject", "sale")]), &slots(&["subject"]), &rules, &sale).as_deref(), Some("sale_sign"));
        // ASCII in names: umlauts written out, accents stripped; a printed title is not cut to two words.
        let flyer = said("A flyer headed Wohnungen für Banker gesucht.", &["flyer", "housing"], "ephemera", &["occasion"]);
        assert_eq!(
            compose(&map(&[("occasion", "Wohnungen für Banker gesucht"), ("type", "flyer")]), &slots(&["occasion", "type"]), &rules, &flyer).as_deref(),
            Some("wohnungen_fuer_banker_gesucht")
        );
        assert_eq!(ascii("Zürich"), "zuerich");
        assert_eq!(ascii("Straße"), "strasse");
        assert_eq!(ascii("café"), "cafe");
        assert_eq!([stem("memes"), stem("boxes"), stem("cities"), stem("kittens"), stem("glass"), stem("painted")], ["meme", "box", "city", "kitten", "glass", "paint"]);
        // A printed title is kept as printed, though the caption paraphrases it (a real answer).
        let printed = said("A flyer seeking 1600 apartments for employees of the planned office tower in Altstetten.", &["housing search", "real estate"], "ephemera", &["occasion", "place"]);
        let flyer_parts = map(&[("occasion", "wohnungen für banker gesucht!"), ("type", "poster"), ("place", "altstetten")]);
        assert_eq!(compose(&flyer_parts, &slots(&["occasion", "type", "place"]), &rules, &printed).as_deref(), Some("wohnungen_fuer_banker_gesucht"));
        // The Gallery's facts are not checked against the answer.
        let named = map(&[("people_named", "józsef"), ("subject", "glass bowl")]);
        assert_eq!(compose(&named, &slots(&["people_named", "subject"]), &rules, &bowl).as_deref(), Some("jozsef_glass_bowl"));
    }

    #[test]
    fn the_first_configured_endpoint_in_the_declared_order_is_used() {
        let workers = || Some(Provider { account: "a".into(), token: "t".into() });
        assert_eq!(crate::declaration::Describe::default().endpoints, [Endpoint::Workers], "hosted by default");
        assert_eq!(Endpoints { order: vec![Endpoint::Workers], local: None, workers: workers() }.first(), Some(Endpoint::Workers));
        assert_eq!(Endpoints { order: vec![Endpoint::Workers], local: None, workers: None }.first(), None, "nothing configured");
    }

    #[test]
    fn previews_are_shrunk_to_the_measured_edge() {
        let big = image::DynamicImage::new_rgb8(1440, 1080);
        let mut bytes = std::io::Cursor::new(Vec::new());
        big.write_to(&mut bytes, image::ImageFormat::Jpeg).unwrap();
        let small = image::load_from_memory(&shrink(bytes.get_ref(), EDGE).unwrap()).unwrap();
        assert_eq!((small.width(), small.height()), (512, 384));
    }

    #[test]
    fn a_persons_description_is_never_replaced() {
        let ours = "A lake.\nKeywords: a, b, c.";
        assert!(may_write(None, None));
        assert!(may_write(Some("  "), None));
        assert!(may_write(Some("Screenshot"), None), "a placeholder");
        assert!(may_write(Some(ours), Some(&hash(ours))), "our own last text");
        assert!(!may_write(Some("Our holiday, day 3"), None), "a person's text");
        assert!(!may_write(Some("Our holiday, day 3"), Some(&hash(ours))), "changed by a person since");
    }

    const LEVELS: &str = r#"
[kinds.theme]
tags = ["records", "things", "other"]
catchall = "other"
[[folders]]
name = "photos"
levels = ["theme"]
[describe.profiles.photos]
fields = { caption = "text", keywords = "phrases", level_theme = "level" }
prompt = "Describe it."
"#;

    const SHOWN_LEVELS: &str = r#"
[kinds.theme]
tags = ["records", "food", "other_theme"]
catchall = "other_theme"
[kinds.theme.names]
other_theme = "other"
[kinds.occasion]
tags = ["jobs", "dining", "other_occasion"]
catchall = "other_occasion"
[kinds.occasion.names]
dining = "food"
other_occasion = "other"
[[folders]]
name = "photos"
levels = ["theme"]
[[folders]]
name = "ephemera"
levels = ["occasion"]
[describe.profiles.photos]
fields = { caption = "text", keywords = "phrases", level_theme = "level" }
[describe.profiles.ephemera]
fields = { caption = "text", keywords = "phrases", level_occasion = "level" }
"#;

    fn facts_of(text: &str) -> Facts {
        Facts { taken: chrono::NaiveDate::from_ymd_opt(2026, 3, 9).unwrap().and_hms_opt(10, 0, 0).unwrap(), place: vec!["frankfurt".to_owned(), "germany".to_owned()], camera: Some("apple iphone 15".to_owned()), text: text.to_owned() }
    }

    #[test]
    fn the_question_names_the_folders_as_they_show_and_the_answer_goes_back_to_the_tag() {
        let declaration = Declaration::parse(SHOWN_LEVELS).unwrap();
        let theme = resolve_for(&declaration, "photos");
        let occasion = resolve_for(&declaration, "ephemera");
        assert_eq!(theme.levels["level_theme"], ["records", "food", "other"]);
        assert_eq!(occasion.levels["level_occasion"], ["jobs", "food", "other"]);
        let answer = |field: &str, value: &str| -> Answer { serde_json::from_value(json!({ field: value })).unwrap() };
        assert_eq!(level_tags(&declaration, &theme, Some(&answer("level_theme", "food"))), ["food"], "the theme `food` is its own tag");
        assert_eq!(level_tags(&declaration, &occasion, Some(&answer("level_occasion", "food"))), ["dining"], "the occasion shown as `food` is the tag `dining`");
        assert_eq!(level_tags(&declaration, &occasion, Some(&answer("level_occasion", "dining"))), ["dining"], "the tag itself is taken as well");
        assert_eq!(level_tags(&declaration, &occasion, Some(&answer("level_occasion", "Other"))), ["other_occasion"]);
        assert_eq!(level_tags(&declaration, &theme, Some(&answer("level_theme", "spaceships"))), ["other_theme"], "outside the list: the catch-all, by its tag");
    }

    #[test]
    fn a_levels_only_question_asks_for_the_missing_fields_alone_and_costs_a_fraction_of_a_description() {
        let declaration = Declaration::parse(SHOWN_LEVELS).unwrap();
        let folder = &declaration.folders[0];
        let profile = resolve_for(&declaration, "photos");
        let tags = |list: &[&str]| -> BTreeSet<String> { list.iter().map(|tag| (*tag).to_owned()).collect() };
        // Nothing, or only the catch-all, of the kind: the field is missing. A specific value: it is not.
        assert_eq!(missing_levels(&declaration, &profile, folder, &tags(&["photos"])), ["level_theme"]);
        assert_eq!(missing_levels(&declaration, &profile, folder, &tags(&["photos", "other_theme"])), ["level_theme"]);
        assert!(missing_levels(&declaration, &profile, folder, &tags(&["photos", "records", "other_theme"])).is_empty());
        let asking = levels_profile(&profile, &["level_theme".to_owned()]);
        assert_eq!(asking.fields.keys().collect::<Vec<_>>(), ["level_theme"]);
        assert_eq!(asking.max_tokens, LEVELS_MAX_TOKENS);
        let body = request(&asking, &[], &facts_of(""), None, true);
        assert_eq!(body["response_format"]["json_schema"]["schema"]["required"], json!(["level_theme"]));
        assert!(body["messages"][0]["content"].as_str().unwrap().contains("exactly one of: records, food, other."));
        // The cost, from the code constants: a picture of 512 pixels and the facts a photo has.
        let full = estimate(&resolve_for(&declaration, "photos"), &facts_of(""), true);
        let levels = estimate(&asking, &facts_of(""), true);
        assert!(levels < full / 2.0, "levels {levels} against a description {full}");
        assert!((3.0..6.5).contains(&levels), "worst case of a levels-only call: {levels} Neurons");
    }

    #[test]
    fn a_levels_only_answer_is_checked_read_back_to_its_tag_and_costs_what_the_provider_reports() {
        let declaration = Declaration::parse(SHOWN_LEVELS).unwrap();
        let asking = levels_profile(&resolve_for(&declaration, "ephemera"), &["level_occasion".to_owned()]);
        // About 430 tokens in (the short question, the closed list, the facts, a 512 pixel picture) and a dozen out.
        let response = json!({"result": {"choices": [{"message": {"content": "{\"level_occasion\": \"food\"}"}}], "usage": {"prompt_tokens": 430, "completion_tokens": 12}}});
        let (answer, units) = check(&response, &asking, &[]);
        let answer = answer.unwrap();
        assert_eq!(level_tags(&declaration, &asking, Some(&answer)), ["dining"]);
        assert!((3.5..5.0).contains(&units), "the units of a levels-only call: {units}");
        let wrong = json!({"result": {"choices": [{"message": {"content": "{\"caption\": \"A flyer.\"}"}}], "usage": {"prompt_tokens": 430, "completion_tokens": 12}}});
        assert!(check(&wrong, &asking, &[]).0.is_err(), "the asked field is the one that must be there");
    }

    #[test]
    fn a_closed_list_is_stated_in_the_question_and_an_answer_outside_it_becomes_the_catchall() {
        let declaration = Declaration::parse(LEVELS).unwrap();
        let profile = resolve_for(&declaration, "photos");
        assert_eq!(profile.levels["level_theme"], ["records", "things", "other"], "the list is the kind's tags");
        let body = request(&profile, &[], &Facts { taken: chrono::NaiveDate::from_ymd_opt(2026, 3, 9).unwrap().and_hms_opt(10, 0, 0).unwrap(), place: Vec::new(), camera: None, text: String::new() }, None, true);
        assert_eq!(body["response_format"]["json_schema"]["schema"]["properties"]["level_theme"]["enum"], serde_json::json!(["records", "things", "other"]));
        let prompt = body["messages"][0]["content"].as_str().unwrap();
        assert!(prompt.contains("The answer for level_theme is exactly one of: records, things, other."), "{prompt}");
        let answer = |theme: &str| -> Answer {
            serde_json::from_value(json!({"caption": "A letter.", "keywords": ["a", "b", "c"], "level_theme": theme})).unwrap()
        };
        assert_eq!(level_tags(&declaration, &profile, Some(&answer("records"))), ["records"]);
        assert_eq!(level_tags(&declaration, &profile, Some(&answer(" Things "))), ["things"], "case and blanks do not matter");
        assert_eq!(level_tags(&declaration, &profile, Some(&answer("spaceships"))), ["other"], "outside the list: the catch-all");
        assert_eq!(level_tags(&declaration, &profile, Some(&answer("none"))), ["other"]);
        assert!(level_tags(&declaration, &profile, None).is_empty());
        assert!(level_tags(&declaration, &resolve_for(&declaration, "unknown"), Some(&answer("records"))).is_empty(), "a profile without the field gives no level");
        // A retry in plain JSON may answer outside the list: the check lets it through, the catch-all takes it.
        let plain = json!({"result": {"choices": [{"message": {"content": "{\"caption\":\"A letter.\",\"keywords\":[\"a\",\"b\",\"c\"],\"level_theme\":\"spaceships\"}"}}],
                           "usage": {"prompt_tokens": 100, "completion_tokens": 20}}});
        assert!(check(&plain, &profile, &[]).0.is_ok());
    }

    #[test]
    fn a_soft_rule_is_reported_as_such_and_a_top_folder_tag_is_never_soft() {
        let declaration = Declaration::parse(
            "[[folders]]\nname = \"photos\"\n[[folders]]\nname = \"ephemera\"\n[[describe.classify]]\ncategory = \"photos\"\nprefix = \"cam_\"\nsoft = true\n",
        )
        .unwrap();
        let none: BTreeSet<String> = BTreeSet::new();
        assert_eq!(category_rule(&declaration, &none, "cam_1.jpg", None), Some(("photos".to_owned(), true)));
        assert_eq!(category_rule(&declaration, &["ephemera".to_owned()].into_iter().collect(), "cam_1.jpg", None), Some(("ephemera".to_owned(), false)), "the owner's own tag first");
        assert_eq!(category_rule(&declaration, &none, "other.jpg", None), None);
    }

    #[tokio::test]
    async fn a_tree_whose_profile_keeps_its_pictures_from_the_paid_model_reads_no_text_for_them() {
        let (server, _, requests) = crate::gallery::tests::fake_gallery_with_requests().await;
        let client = immich_api::Client::new(&server, None, "cimx-tests").unwrap();
        let declaration = Declaration::parse("media = \"video\"\n[[folders]]\nname = \"clips\"\n[describe.profiles.default]\nmodel = false\n").unwrap();
        let state = std::env::temp_dir().join(format!("cimx-describe-videos-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        let endpoints = Endpoints { order: Vec::new(), local: None, workers: None };
        let selection = Selection { limit: 10, ..Selection::default() };
        let run = run(&client, &declaration, &state, &selection, &endpoints, Mode::Plan).await.unwrap();
        assert_eq!(run.items.iter().map(|item| (item.id.as_str(), item.status.as_str())).collect::<Vec<_>>(), [("clip", "not-sent")], "the one video that is shown, and no image");
        assert!(requests.lock().unwrap().iter().all(|line| !line.contains("/ocr")), "no text was asked for: {:?}", requests.lock().unwrap());
    }
}

#[cfg(test)]
mod level_tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    type Seen = Arc<Mutex<Vec<String>>>;

    /// A Gallery with the picture p1, and a model that answers every call with the theme `things`. With `stacked`, p1
    /// leads a stack whose member p2 was given the theme `records` by hand. Returns its address and the requests it got.
    async fn gallery(stacked: bool) -> (String, Seen) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let server = format!("http://{}", listener.local_addr().unwrap());
        let seen = Seen::default();
        let kept = seen.clone();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let kept = kept.clone();
                tokio::spawn(async move {
                    let mut got = Vec::new();
                    let mut chunk = [0u8; 65536];
                    loop {
                        let n = stream.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 { break; }
                        got.extend_from_slice(&chunk[..n]);
                        if let Some(end) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                            let head = String::from_utf8_lossy(&got[..end]).to_lowercase();
                            let len: usize = head.lines().find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse().ok()).unwrap_or(0);
                            if got.len() >= end + 4 + len { break; }
                        }
                    }
                    let text = String::from_utf8_lossy(&got).into_owned();
                    let line = text.lines().next().unwrap_or_default().to_owned();
                    let sent = text.split("\r\n\r\n").nth(1).unwrap_or_default().to_owned();
                    let item = r#"{"id":"p1","originalFileName":"a.jpg","fileCreatedAt":"2026-03-09T10:00:00.000Z","localDateTime":"2026-03-09T10:00:00.000Z","type":"IMAGE","visibility":"timeline","isTrashed":false}"#;
                    let member = item.replace(r#""p1""#, r#""p2""#);
                    let tag = |id: &str| format!(r#"{{"id":"id-{id}","name":"{id}","value":"{id}","createdAt":"2026-01-01T00:00:00.000Z","updatedAt":"2026-01-01T00:00:00.000Z"}}"#);
                    let body = if line.contains("/model") {
                        r#"{"choices":[{"message":{"content":"{\"caption\":\"a table\",\"keywords\":[\"a\",\"b\",\"c\"],\"level_theme\":\"things\"}"}}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#.to_owned()
                    } else if line.contains("/search/metadata") {
                        let every = !sent.contains("tagIds") || sent.contains("id-photos");
                        let items = match (stacked, every, sent.contains("id-records")) {
                            (false, true, _) | (false, _, true) => item.to_owned(),
                            (true, true, _) => format!("{item},{member}"),
                            (true, _, true) => member.clone(),
                            _ => String::new(),
                        };
                        format!(r#"{{"assets":{{"items":[{items}],"nextCursor":null}}}}"#)
                    } else if stacked && line.starts_with("GET") && line.contains("/api/stacks") {
                        format!(r#"[{{"id":"s1","primaryAssetId":"p1","assets":[{item},{member}]}}]"#)
                    } else if line.starts_with("GET") && line.contains("/api/tags") {
                        format!("[{},{},{},{}]", tag("photos"), tag("records"), tag("things"), tag("other"))
                    } else if line.starts_with("GET") && line.contains("/api/assets/p1 ") {
                        item.to_owned()
                    } else if line.contains("/tags/assets") {
                        r#"{"count":1}"#.to_owned()
                    } else if line.starts_with("PUT") && line.contains("/api/assets/p1 ") {
                        item.to_owned()
                    } else {
                        "[]".to_owned()
                    };
                    kept.lock().unwrap().push(format!("{line} | {sent}"));
                    let answer = format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len());
                    let _ = stream.write_all(answer.as_bytes()).await;
                    let _ = stream.shutdown().await;
                });
            }
        });
        (server, seen)
    }

    fn declared() -> Declaration {
        Declaration::parse("[kinds.theme]\ntags = [\"records\", \"things\", \"other\"]\ncatchall = \"other\"\n[[folders]]\nname = \"photos\"\nlevels = [\"theme\"]\ncomplete = true\n[describe.profiles.photos]\nfields = { caption = \"text\", keywords = \"phrases\", level_theme = \"level\" }\nprompt = \"Describe it.\"\ntext_only_from = 0\n").unwrap()
    }

    fn scratch(name: &str) -> std::path::PathBuf {
        let state = std::env::temp_dir().join(format!("cimx-level-test-{name}-{}", std::process::id()));
        std::fs::create_dir_all(&state).unwrap();
        state
    }

    fn local(server: &str) -> Endpoints {
        Endpoints { order: vec![Endpoint::Local], local: Some(crate::declaration::Local { url: format!("{server}/model"), model: "m".into() }), workers: None }
    }

    #[tokio::test]
    async fn a_level_value_given_by_hand_is_not_joined_by_the_models() {
        let (server, seen) = gallery(false).await;
        let state = scratch("described");
        let client = immich_api::Client::new(&server, None, "test").unwrap();
        run(&client, &declared(), &state, &Selection { limit: 5, ..Default::default() }, &local(&server), Mode::Apply).await.unwrap();
        std::fs::remove_dir_all(&state).unwrap();
        let seen = seen.lock().unwrap();
        assert!(seen.iter().any(|line| line.contains("/model")), "the model was not asked: {seen:?}");
        assert!(!seen.iter().any(|line| line.contains("/tags/assets") && line.contains("id-things")), "the model's value was put beside the one given by hand");
    }

    #[tokio::test]
    async fn a_stack_member_keeps_the_level_value_given_by_hand_when_its_leader_is_asked() {
        let (server, seen) = gallery(true).await;
        let state = scratch("stacked");
        std::fs::write(done_file(&state), r#"["p1"]"#).unwrap();
        let client = immich_api::Client::new(&server, None, "test").unwrap();
        levels_run(&client, &declared(), &state, 5, &local(&server), Mode::Apply).await.unwrap();
        std::fs::remove_dir_all(&state).unwrap();
        let seen = seen.lock().unwrap();
        let things: Vec<&String> = seen.iter().filter(|line| line.contains("/tags/assets") && line.contains("id-things")).collect();
        assert!(things.iter().any(|line| line.contains(r#""p1""#)), "the leader got no value: {seen:?}");
        assert!(!things.iter().any(|line| line.contains(r#""p2""#)), "the member has two values: {things:?}");
    }
}
