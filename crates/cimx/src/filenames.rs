//! Machine names applied to the files: a described picture whose file name no person gave (a camera's, a phone's, a
//! messenger's, a screenshot tool's, a generator's, or one this machinery gave earlier) is renamed for real to the
//! name composed from its record ([`crate::rename`]). A name a person gave is never touched. The members of a stack
//! share the lead's name, told apart by a number (`beach_1.jpg`, `beach_2.jpg`), the only place a number appears.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Serialize;

use crate::declaration::Declaration;

/// Whether a file name was made by a machine: once digits, hexadecimal runs and the declared machine words (`img`,
/// `camphoto`, `screenshot`, ...) are taken out, no word is left. `ours` is a name this machinery composed, which may
/// be composed again.
pub fn machine_made(file_name: &str, machine_words: &[String], ours: Option<&str>) -> bool {
    let stem = Path::new(file_name).file_stem().map(|stem| stem.to_string_lossy().to_lowercase()).unwrap_or_default();
    if let Some(ours) = ours {
        let base = stem.rsplit_once('_').filter(|(_, number)| !number.is_empty() && number.chars().all(|character| character.is_ascii_digit())).map_or(stem.as_str(), |(base, _)| base);
        if base == ours || stem == ours {
            return true;
        }
    }
    let stem = without_uuids(&stem);
    stem.split(|character: char| !character.is_alphanumeric()).filter(|token| !token.is_empty()).all(|token| {
        let hex = token.len() >= 6 && token.chars().all(|character| character.is_ascii_hexdigit()) && token.chars().any(|character| character.is_ascii_digit());
        // A token is machine-made when its letters, split at digits, are all machine words.
        let words: Vec<&str> = token.split(|character: char| character.is_ascii_digit()).filter(|word| !word.is_empty()).collect();
        hex || words.iter().all(|word| machine_words.iter().any(|machine| machine == word))
    })
}

/// The text with every UUID (8-4-4-4-12 hexadecimal digits) taken out.
fn without_uuids(text: &str) -> String {
    let characters: Vec<char> = text.chars().collect();
    let shape = [8, 4, 4, 4, 12];
    let mut out = String::new();
    let mut at = 0;
    while at < characters.len() {
        let mut end = at;
        let fits = shape.iter().enumerate().all(|(index, length)| {
            let group_fits = characters.get(end..end + length).is_some_and(|group| group.iter().all(char::is_ascii_hexdigit));
            end += length;
            let dash_fits = index == shape.len() - 1 || characters.get(end) == Some(&'-');
            end += usize::from(index < shape.len() - 1);
            group_fits && dash_fits
        });
        if fits {
            out.push(' ');
            at = end;
        } else {
            out.push(characters[at]);
            at += 1;
        }
    }
    out
}

/// One file the names would rename.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Planned {
    pub id: String,
    pub old: String,
    pub new: String,
}

/// The new file name, in lower case: the composed name, a stack member's number, the old file's extension.
pub fn file_name(name: &str, number: Option<usize>, old: &str) -> String {
    let extension = Path::new(old).extension().map(|extension| extension.to_string_lossy().to_lowercase()).unwrap_or_default();
    let base = match number {
        Some(number) => format!("{name}_{number}"),
        None => name.to_owned(),
    };
    let name = if extension.is_empty() { base } else { format!("{base}.{extension}") };
    crate::case::lower(&name)
}

/// The files to rename: every described picture whose file name a machine made and whose composed name differs.
pub async fn plan(client: &immich_api::Client, declaration: &Declaration, state: &Path) -> anyhow::Result<Vec<Planned>> {
    let machine_words = &declaration.describe.names.machine_words;
    // A stack's members in order, the lead first, by picture.
    let mut numbers: BTreeMap<String, (String, usize)> = BTreeMap::new();
    for stack in client.stacks(None).await? {
        let mut members: Vec<String> = vec![stack.primary_asset_id.clone()];
        members.extend(stack.assets.iter().map(|asset| asset.id.clone()).filter(|id| *id != stack.primary_asset_id));
        for (index, id) in members.iter().enumerate() {
            numbers.insert(id.clone(), (stack.primary_asset_id.clone(), index + 1));
        }
    }
    let described: BTreeSet<String> = crate::describe::described(state);
    let mut planned = Vec::new();
    for asset in client.search_all_assets(&immich_api::AssetQuery::default(), 1000).await?.into_iter().filter(|asset| !asset.is_trashed) {
        let id = asset.id.clone();
        // A member's record is its lead's (one description serves a stack).
        let (record_of, number) = match numbers.get(&id) {
            Some((lead, number)) => (lead.clone(), Some(*number)),
            None => (id.clone(), None),
        };
        if !described.contains(&record_of) && !described.contains(&id) {
            continue;
        }
        let Ok(entry) = client.asset_metadata_entry(&id, crate::describe::METADATA_KEY).await else { continue };
        let Ok(record) = serde_json::from_value::<crate::describe::Record>(entry.value) else { continue };
        let Some(name) = record.name.as_deref() else { continue };
        if !machine_made(&asset.original_file_name, machine_words, Some(name)) {
            continue;
        }
        let new = file_name(name, number, &asset.original_file_name);
        if new != asset.original_file_name {
            planned.push(Planned { id, old: asset.original_file_name.clone(), new });
        }
    }
    Ok(planned)
}

/// Rename the planned files, one at a time; each result is the new id or why it was not renamed.
pub async fn apply(client: &immich_api::Client, state: &Path, planned: &[Planned]) -> Vec<(Planned, Result<String, String>)> {
    let mut done = Vec::new();
    for item in planned {
        let result = crate::rename::rename(client, state, &item.id, &item.new, crate::rename::Options::default()).await.map_err(|error| error.to_string());
        done.push((item.clone(), result));
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words() -> Vec<String> {
        crate::declaration::NameRules::default().machine_words
    }

    #[test]
    fn machine_names_are_told_from_names_a_person_gave() {
        for machine in [
            "IMG_1027.HEIC",
            "4F0BD805-BAFC-4F17-8619-501F6502F1A6.jpg",
            "camphoto_1594243340.jpg",
            "screenshot_20260304_023136.png",
            "IMG_E5C2A1B0-1111-2222-3333-444455556666.jpg",
            "ccti_1789418668_.png",
            "incoming-1b2c3d4e-0000-1111-2222-333344445555.jpg",
            "Screenshot from 2024-01-03 10-30-00.png",
            "ScreenRecording_01-02-2025 10-11-12_1.mp4",
            "c5efe2f8eecb4b1e9c7a0d.jpg",
            "PXL_20240101_123456789.jpg",
        ] {
            assert!(machine_made(machine, &words(), None), "{machine}");
        }
        for person in ["starry-night-comfyui_00001_.png", "profile.jpg", "Bewerbungsfoto-Anzug_B&W_cr.jpg", "holiday_rome.jpg", "nixlock-preview.png"] {
            assert!(!machine_made(person, &words(), None), "{person}");
        }
        assert!(machine_made("lake_mountains.jpg", &words(), Some("lake_mountains")), "our own name may be composed again");
        assert!(machine_made("lake_mountains_2.jpg", &words(), Some("lake_mountains")), "also a stack member's");
        assert!(!machine_made("lake_mountains.jpg", &words(), Some("beach")), "a name nobody here composed");
    }

    #[test]
    fn a_stack_member_is_numbered_and_the_type_stays() {
        assert_eq!(file_name("lake_mountains", None, "IMG_1.HEIC"), "lake_mountains.heic");
        assert_eq!(file_name("lake_mountains", Some(2), "IMG_2.JPG"), "lake_mountains_2.jpg");
        assert_eq!(file_name("notes", None, "README"), "notes");
    }
}
