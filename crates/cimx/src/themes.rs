//! Values of a level proposed by machine (the themes of `photos`, the fields of `inspirations`): read from the words
//! the describing step kept for each picture of the folder, without a model call. A proposal is stored in the state
//! folder and shown; it changes nothing in the Gallery. A value is used only once a person declares it among the
//! kind's tags: then the pictures the proposal gave it, and new pictures whose words name it, get that tag.
//!
//! How a proposal is made: every described picture of the folder gives its keywords (and its setting and subject
//! parts) as word stems, without the declared dropped words, digits, and words that are tags already. The stem held by
//! the most pictures becomes the first value; its pictures are taken out, and the stem held by the most of the rest
//! becomes the next, until `max` values or until no stem is held by `least` of the pictures (at least two). Each value
//! is written as the form of its stem the pictures use most. A picture takes the first value it holds.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};

use crate::declaration::{Declaration, Themes};
use crate::describe::{stem, Record, METADATA_KEY};

/// The parts of a record, besides its keywords, that say what a picture shows.
const SHOWN_PARTS: [&str; 2] = ["setting", "subject"];

/// One proposed value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Value {
    pub value: String,
    /// The stem the pictures were matched by.
    pub stem: String,
    /// How many pictures it was given.
    pub pictures: usize,
    /// A few of them, to look at.
    pub examples: Vec<String>,
}

/// A proposal for one level of one top folder.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Proposal {
    pub folder: String,
    pub kind: String,
    /// The folder's described pictures the proposal was made from.
    pub described: usize,
    pub values: Vec<Value>,
    /// The value given to each picture, by Asset id.
    pub assignments: BTreeMap<String, String>,
    pub at: String,
}

impl Proposal {
    /// The declaration lines that would adopt every proposed value (for a person to edit and adopt, or not).
    pub fn toml(&self) -> String {
        let values: Vec<String> = self.values.iter().map(|value| format!("{:?}", value.value)).collect();
        format!("[kinds.{}]\ntags = [{}]\n", self.kind, values.join(", "))
    }
}

fn proposal_file(state: &Path, themes: &Themes) -> PathBuf {
    state.join("themes").join(format!("{}.{}.json", themes.folder, themes.kind))
}

/// The proposal kept for this level, if one was made.
pub fn kept(state: &Path, themes: &Themes) -> Option<Proposal> {
    std::fs::read(proposal_file(state, themes)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok())
}

fn keep(state: &Path, themes: &Themes, proposal: &Proposal) -> std::io::Result<()> {
    std::fs::create_dir_all(state.join("themes"))?;
    crate::drive::write_durably(&proposal_file(state, themes), &serde_json::to_vec_pretty(proposal).map_err(std::io::Error::other)?)
}

/// The word stems a record gives, each with the form it was written in.
pub fn words_of(record: &Record, dropped: &BTreeSet<String>) -> BTreeMap<String, String> {
    let mut texts: Vec<String> = Vec::new();
    if let Some(answer) = &record.answer {
        match &answer.get("keywords") {
            Some(serde_json::Value::Array(items)) => texts.extend(items.iter().filter_map(|item| item.as_str().map(str::to_owned))),
            Some(serde_json::Value::String(text)) => texts.push(text.clone()),
            _ => {}
        }
    }
    texts.extend(SHOWN_PARTS.iter().filter_map(|part| record.parts.get(*part).cloned()));
    let mut words = BTreeMap::new();
    for text in texts {
        for word in text.split(|character: char| !character.is_alphanumeric()).filter(|word| !word.is_empty()) {
            let word = crate::describe::ascii(&word.to_lowercase());
            if word.len() < 3 || word.chars().any(|character| character.is_ascii_digit()) || dropped.contains(&word) {
                continue;
            }
            words.entry(stem(&word)).or_insert(word);
        }
    }
    words
}

/// Make the values from each picture's stems (with the forms they were written in): see the module's description.
pub fn propose(pictures: &BTreeMap<String, BTreeMap<String, String>>, max: usize, least: f64) -> (Vec<Value>, BTreeMap<String, String>) {
    let floor = ((pictures.len() as f64 * least).ceil() as usize).max(2);
    let mut uncovered: BTreeSet<&String> = pictures.keys().collect();
    let mut values = Vec::new();
    let mut assignments = BTreeMap::new();
    while values.len() < max {
        let mut counts: BTreeMap<&String, usize> = BTreeMap::new();
        for id in &uncovered {
            for stem in pictures[*id].keys() {
                *counts.entry(stem).or_default() += 1;
            }
        }
        // The most held stem; on a tie the one first in order, so a proposal is the same for the same pictures.
        let Some((best, count)) = counts.into_iter().max_by(|left, right| left.1.cmp(&right.1).then(right.0.cmp(left.0))) else { break };
        if count < floor {
            break;
        }
        let best = best.clone();
        let holders: Vec<String> = uncovered.iter().filter(|id| pictures[**id].contains_key(&best)).map(|id| (*id).clone()).collect();
        let mut forms: BTreeMap<&String, usize> = BTreeMap::new();
        for id in &holders {
            *forms.entry(&pictures[id][&best]).or_default() += 1;
        }
        let value = forms.into_iter().max_by(|left, right| left.1.cmp(&right.1).then(right.0.cmp(left.0))).map(|(form, _)| form.clone()).unwrap_or_else(|| best.clone());
        for id in &holders {
            uncovered.remove(id);
            assignments.insert(id.clone(), value.clone());
        }
        values.push(Value { value, stem: best, pictures: holders.len(), examples: holders.iter().take(3).cloned().collect() });
    }
    (values, assignments)
}

/// The records of these pictures, as the describing step kept them in the Gallery; a stack member described with its
/// lead (`from`) takes the lead's record.
async fn records(client: &immich_api::Client, ids: &[String]) -> BTreeMap<String, Record> {
    let fetch = |id: String| async move {
        let record = client.asset_metadata_entry(&id, METADATA_KEY).await.ok().and_then(|entry| serde_json::from_value::<Record>(entry.value).ok());
        (id, record)
    };
    let mut found: BTreeMap<String, Record> = futures_util::stream::iter(ids.iter().cloned()).map(fetch).buffer_unordered(8).filter_map(|(id, record)| async move { record.map(|record| (id, record)) }).collect().await;
    let leads: Vec<(String, String)> = found.iter().filter(|(_, record)| record.answer.is_none()).filter_map(|(id, record)| record.from.clone().map(|from| (id.clone(), from))).collect();
    for (id, from) in leads {
        let lead = match found.get(&from) {
            Some(lead) => Some(lead.clone()),
            None => client.asset_metadata_entry(&from, METADATA_KEY).await.ok().and_then(|entry| serde_json::from_value::<Record>(entry.value).ok()),
        };
        match lead {
            Some(lead) => {
                found.insert(id, lead);
            }
            None => {
                found.remove(&id);
            }
        }
    }
    found
}

/// The words no value is made of: the declared dropped words and every tag of the declaration.
fn dropped(declaration: &Declaration) -> BTreeSet<String> {
    declaration.describe.names.drop.iter().cloned().chain(declaration.tags().into_iter().map(|tag| tag.to_lowercase())).collect()
}

/// The pictures of a top folder (by its tag), from the library.
fn in_folder(declaration: &Declaration, library: &crate::layout::Library, folder: &str) -> Vec<String> {
    let Some(tag) = declaration.folders.iter().find(|candidate| candidate.name == folder).map(|folder| folder.tag().to_owned()) else { return Vec::new() };
    library.pictures.iter().filter(|(_, picture)| picture.tags.contains(&tag)).map(|(id, _)| id.clone()).collect()
}

/// Make the proposal for one declared level from the described pictures of its folder, and keep it in `state`.
pub async fn make(client: &immich_api::Client, declaration: &Declaration, library: &crate::layout::Library, state: &Path, themes: &Themes) -> anyhow::Result<Proposal> {
    let ids = in_folder(declaration, library, &themes.folder);
    let dropped = dropped(declaration);
    let pictures: BTreeMap<String, BTreeMap<String, String>> =
        records(client, &ids).await.into_iter().map(|(id, record)| (id, words_of(&record, &dropped))).filter(|(_, words)| !words.is_empty()).collect();
    let (values, assignments) = propose(&pictures, themes.max, themes.least);
    let proposal = Proposal { folder: themes.folder.clone(), kind: themes.kind.clone(), described: pictures.len(), values, assignments, at: chrono::Utc::now().to_rfc3339() };
    keep(state, themes, &proposal)?;
    Ok(proposal)
}

/// What adopting gives: per adopted value, the pictures that get it.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Adopted {
    pub folder: String,
    pub kind: String,
    pub tag: BTreeMap<String, BTreeSet<String>>,
    pub applied: bool,
}

/// The value a picture gets from the adopted values: the proposal's, if adopted; else the first adopted value (in the
/// declaration's order) whose stem its words hold.
pub fn choose(adopted: &[String], proposal: Option<&Proposal>, id: &str, words: &BTreeMap<String, String>) -> Option<String> {
    if let Some(value) = proposal.and_then(|proposal| proposal.assignments.get(id)).filter(|value| adopted.contains(value)) {
        return Some(value.clone());
    }
    adopted.iter().find(|value| words.contains_key(&stem(&value.to_lowercase()))).cloned()
}

/// Give the adopted values (those declared among the kind's tags) to the folder's pictures that carry no value of the
/// kind yet; `apply` false: say what would be tagged. Values only proposed are never used.
pub async fn adopt(client: &immich_api::Client, declaration: &Declaration, library: &crate::layout::Library, state: &Path, themes: &Themes, apply: bool) -> anyhow::Result<Adopted> {
    let adopted: Vec<String> = declaration.kinds.get(&themes.kind).map(|kind| kind.tags.clone()).unwrap_or_default();
    let mut result = Adopted { folder: themes.folder.clone(), kind: themes.kind.clone(), applied: apply, ..Adopted::default() };
    if adopted.is_empty() {
        return Ok(result);
    }
    let lacking: Vec<String> = in_folder(declaration, library, &themes.folder)
        .into_iter()
        .filter(|id| !library.pictures[id].tags.iter().any(|tag| adopted.contains(tag)))
        .collect();
    let proposal = kept(state, themes);
    let dropped: BTreeSet<String> = declaration.describe.names.drop.iter().cloned().collect();
    for (id, record) in records(client, &lacking).await {
        if let Some(value) = choose(&adopted, proposal.as_ref(), &id, &words_of(&record, &dropped)) {
            result.tag.entry(value).or_default().insert(id);
        }
    }
    if apply && !result.tag.is_empty() {
        let values: Vec<String> = result.tag.keys().cloned().collect();
        let tags = client.upsert_tags(&values).await?;
        crate::gallery::wait_for_metadata(client, std::time::Duration::from_secs(120)).await;
        for tag in tags {
            if let Some(ids) = result.tag.get(&tag.value) {
                client.tag_assets_with(std::slice::from_ref(&tag.id), &ids.iter().cloned().collect::<Vec<_>>()).await?;
            }
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(list: &[&str]) -> BTreeMap<String, String> {
        list.iter().map(|word| (stem(word), (*word).to_owned())).collect()
    }

    #[test]
    fn the_most_held_words_become_values_and_each_picture_takes_the_first_it_holds() {
        let pictures: BTreeMap<String, BTreeMap<String, String>> = [
            ("a", words(&["mountains", "lake"])),
            ("b", words(&["mountain", "snow"])),
            ("c", words(&["mountains", "hiking"])),
            ("d", words(&["kitchen", "food"])),
            ("e", words(&["food", "table"])),
            ("f", words(&["cat"])),
        ]
        .into_iter()
        .map(|(id, words)| (id.to_owned(), words))
        .collect();
        let (values, assignments) = propose(&pictures, 12, 0.0);
        assert_eq!(values.iter().map(|value| (value.value.as_str(), value.pictures)).collect::<Vec<_>>(), [("mountains", 3), ("food", 2)]);
        assert_eq!(assignments["b"], "mountains", "one stem, the form most pictures use");
        assert_eq!(assignments["e"], "food");
        assert!(!assignments.contains_key("f"), "a word one picture holds is no value");
        let (capped, _) = propose(&pictures, 1, 0.0);
        assert_eq!(capped.len(), 1);
        let (none, _) = propose(&pictures, 12, 0.6);
        assert!(none.is_empty(), "no stem is held by 60 percent of the pictures");
    }

    #[test]
    fn only_adopted_values_are_given() {
        let proposal = Proposal {
            folder: "photos".into(),
            kind: "theme".into(),
            described: 2,
            values: Vec::new(),
            assignments: [("a".to_owned(), "mountains".to_owned()), ("b".to_owned(), "food".to_owned())].into_iter().collect(),
            at: String::new(),
        };
        let adopted = vec!["mountains".to_owned()];
        assert_eq!(choose(&adopted, Some(&proposal), "a", &BTreeMap::new()).as_deref(), Some("mountains"));
        assert_eq!(choose(&adopted, Some(&proposal), "b", &words(&["food"])), None, "proposed, not adopted");
        assert_eq!(choose(&adopted, None, "c", &words(&["mountain", "lake"])).as_deref(), Some("mountains"), "a new picture by its words");
        assert_eq!(proposal.toml(), "[kinds.theme]\ntags = []\n");
    }

    #[test]
    fn a_records_words_leave_out_digits_short_and_dropped_words_and_tags() {
        let mut record: Record = serde_json::from_value(serde_json::json!({
            "v": 1, "prompt": "", "model": "", "category": "photos", "category_found": null, "text_only": false, "facts": "",
            "answer": {"keywords": ["Mountain lake", "2024", "photo", "a"]}, "parts": {"setting": "alpine meadow", "city": "zug"},
            "name": null, "wrote": null, "from": null, "status": "ok", "attempts": 1, "neurons": 0.0, "at": ""
        }))
        .unwrap();
        let dropped: BTreeSet<String> = ["photo".to_owned()].into_iter().collect();
        let found = words_of(&record, &dropped);
        assert_eq!(found.values().cloned().collect::<BTreeSet<_>>(), ["alpine", "lake", "meadow", "mountain"].into_iter().map(str::to_owned).collect());
        record.answer = None;
        assert_eq!(words_of(&record, &dropped).len(), 2, "the setting part alone");
    }
}
