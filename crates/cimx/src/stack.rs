//! Stacks: pictures taken together are stacked, so the timeline shows one, and a later description is made once for
//! the stack. No model call: the rules use the camera, the time and the Gallery's own similarity.
//!
//! | Rule | Joins |
//! |---|---|
//! | burst | the same camera model, at most 2 s apart |
//! | series | the same camera model, 2 to 10 s apart, and the second among the 3 the Gallery finds most like the first |
//! | camera-less series | no camera, the same name family (`camphoto`, a UUID name, PNG), under 10 s apart, and similar as above |
//! | duplicates | the Gallery's own groups of look-alikes |
//!
//! Never stacked: videos, pictures already in a stack, and pictures whose albums or top folder tags differ (an album
//! picture shows only in its album; a screenshot never stacks with a photo). The primary is a favourite, else the
//! earliest taken.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::NaiveDateTime;
use serde::Serialize;

/// A still the rules may stack.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Still {
    pub id: String,
    pub taken: NaiveDateTime,
    pub camera: Option<String>,
    pub name: String,
    pub favourite: bool,
    /// Its albums and its top folder tags: only stills with the same can share a stack.
    pub group: (BTreeSet<String>, BTreeSet<String>),
}

/// Why two stills are joined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Rule {
    Burst,
    Series,
    CameraLessSeries,
    Duplicates,
}

/// A pair the rules would join: at once (`Burst`), or once the Gallery finds them similar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub first: String,
    pub second: String,
    pub rule: Rule,
}

impl Candidate {
    pub fn needs_similarity(&self) -> bool {
        matches!(self.rule, Rule::Series | Rule::CameraLessSeries)
    }
}

/// A stack the rules make: the primary first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Proposal {
    pub members: Vec<String>,
    pub rules: BTreeSet<Rule>,
}

/// The name family of a camera-less still: `camphoto`, `uuid`, `png`; `None` joins nothing.
fn family(name: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    let stem = lower.rsplit_once('.').map_or(lower.as_str(), |(stem, _)| stem);
    if lower.starts_with("camphoto") {
        Some("camphoto")
    } else if stem.len() == 36 && stem.chars().all(|character| character.is_ascii_hexdigit() || character == '-') {
        Some("uuid")
    } else if lower.ends_with(".png") {
        Some("png")
    } else {
        None
    }
}

/// The pairs of consecutive stills (by time, within one camera or one name family) the rules would join.
pub fn candidates(stills: &[Still]) -> Vec<Candidate> {
    let mut streams: BTreeMap<String, Vec<&Still>> = BTreeMap::new();
    for still in stills {
        let key = match (&still.camera, family(&still.name)) {
            (Some(camera), _) => format!("camera:{camera}"),
            (None, Some(family)) => format!("family:{family}"),
            (None, None) => continue,
        };
        streams.entry(key).or_default().push(still);
    }
    let mut found = Vec::new();
    for stream in streams.values_mut() {
        stream.sort_by(|left, right| left.taken.cmp(&right.taken).then_with(|| left.id.cmp(&right.id)));
        for pair in stream.windows(2) {
            let (first, second) = (pair[0], pair[1]);
            if first.group != second.group {
                continue;
            }
            let gap = (second.taken - first.taken).num_milliseconds();
            let rule = match (&first.camera, gap) {
                (Some(_), 0..=2000) => Rule::Burst,
                (Some(_), 2001..=10_000) => Rule::Series,
                (None, 0..=9_999) => Rule::CameraLessSeries,
                _ => continue,
            };
            found.push(Candidate { first: first.id.clone(), second: second.id.clone(), rule });
        }
    }
    found
}

/// The stacks: the joined pairs (bursts, and the pairs `similar` confirms) and the Gallery's duplicate groups, merged.
pub fn propose(stills: &[Still], joined: &[Candidate], duplicates: &[Vec<String>]) -> Vec<Proposal> {
    let index: HashMap<&str, usize> = stills.iter().enumerate().map(|(position, still)| (still.id.as_str(), position)).collect();
    let mut parent: Vec<usize> = (0..stills.len()).collect();
    fn root(parent: &mut [usize], mut node: usize) -> usize {
        while parent[node] != node {
            parent[node] = parent[parent[node]];
            node = parent[node];
        }
        node
    }
    let mut reasons: Vec<(usize, Rule)> = Vec::new();
    let mut join = |first: &str, second: &str, rule: Rule, parent: &mut Vec<usize>| {
        let (Some(&first), Some(&second)) = (index.get(first), index.get(second)) else { return };
        if stills[first].group != stills[second].group {
            return;
        }
        let (left, right) = (root(parent, first), root(parent, second));
        parent[left] = right;
        reasons.push((first, rule));
    };
    for candidate in joined {
        join(&candidate.first, &candidate.second, candidate.rule, &mut parent);
    }
    for group in duplicates {
        for pair in group.windows(2) {
            join(&pair[0], &pair[1], Rule::Duplicates, &mut parent);
        }
    }
    let mut stacks: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for position in 0..stills.len() {
        let top = root(&mut parent, position);
        stacks.entry(top).or_default().push(position);
    }
    let mut rules_of: BTreeMap<usize, BTreeSet<Rule>> = BTreeMap::new();
    for (position, rule) in reasons {
        let top = root(&mut parent, position);
        rules_of.entry(top).or_default().insert(rule);
    }
    let mut proposals: Vec<Proposal> = stacks
        .into_iter()
        .filter(|(_, members)| members.len() > 1)
        .map(|(top, mut members)| {
            members.sort_by(|left, right| {
                let (left, right) = (&stills[*left], &stills[*right]);
                right.favourite.cmp(&left.favourite).then_with(|| left.taken.cmp(&right.taken)).then_with(|| left.id.cmp(&right.id))
            });
            Proposal { members: members.into_iter().map(|position| stills[position].id.clone()).collect(), rules: rules_of.remove(&top).unwrap_or_default() }
        })
        .collect();
    proposals.sort_by(|left, right| left.members.cmp(&right.members));
    proposals
}

/// What a run found, and what `--apply` made.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Run {
    pub stacks: Vec<Proposal>,
    pub pictures: usize,
    pub calls_saved: usize,
    pub similarity_checks: usize,
    pub made: usize,
}

/// Find the stacks of the library; with `apply`, make them (`POST /stacks`, the primary first).
pub async fn run(client: &immich_api::Client, declaration: &crate::declaration::Declaration, apply: bool) -> Result<Run, immich_api::ApiError> {
    use futures_util::StreamExt;
    let library = crate::gallery::read_library(client, crate::declaration::Media::Image, false).await?;
    let top: BTreeSet<&str> = declaration.folders.iter().map(|folder| folder.tag()).collect();
    let mut albums_of: HashMap<&str, BTreeSet<String>> = HashMap::new();
    for album in &library.albums {
        for id in &album.asset_ids {
            albums_of.entry(id.as_str()).or_default().insert(album.id.clone());
        }
    }
    let all = client.search_all_assets(&immich_api::AssetQuery::default(), 1000).await?;
    let stills: Vec<Still> = all
        .into_iter()
        .filter(|asset| {
            asset.kind == immich_api::asset::AssetKind::Image
                && !asset.is_trashed
                && asset.stack_id.is_none()
                && matches!(asset.visibility, immich_api::Visibility::Timeline | immich_api::Visibility::Archive)
        })
        .map(|asset| {
            let tags: BTreeSet<String> = library.pictures.get(&asset.id).map(|picture| picture.tags.iter().filter(|tag| top.contains(tag.as_str())).cloned().collect()).unwrap_or_default();
            Still {
                group: (albums_of.get(asset.id.as_str()).cloned().unwrap_or_default(), tags),
                camera: asset.model.clone(),
                taken: asset.local_date_time,
                name: asset.original_file_name.clone(),
                favourite: asset.is_favorite,
                id: asset.id,
            }
        })
        .collect();
    let found = candidates(&stills);
    let checks: Vec<&Candidate> = found.iter().filter(|candidate| candidate.needs_similarity()).collect();
    let confirmed: Vec<bool> = futures_util::stream::iter(checks.iter().map(|candidate| (*candidate).clone()))
        .map(|candidate| async move {
            let query = immich_api::SmartQuery { similar_to: Some(candidate.first.clone()), ..immich_api::SmartQuery::default() };
            // A Gallery without similarity (machine learning off, or no embedding yet) joins nothing by this rule.
            match client.smart_search(&query, 4).await {
                Ok(nearest) => nearest.iter().filter(|asset| asset.id != candidate.first).take(3).any(|asset| asset.id == candidate.second),
                Err(error) => {
                    log::debug!("no similarity for {}: {error}", candidate.first);
                    false
                }
            }
        })
        .buffered(4)
        .collect()
        .await;
    let mut joined: Vec<Candidate> = found.iter().filter(|candidate| !candidate.needs_similarity()).cloned().collect();
    joined.extend(checks.iter().zip(&confirmed).filter(|(_, similar)| **similar).map(|(candidate, _)| (*candidate).clone()));
    let duplicates: Vec<Vec<String>> =
        client.duplicates().await.unwrap_or_default().into_iter().map(|group| group.assets.into_iter().map(|asset| asset.id).collect()).collect();
    let stacks = propose(&stills, &joined, &duplicates);
    let mut made = 0;
    if apply {
        for stack in &stacks {
            client.create_stack(&stack.members).await?;
            made += 1;
        }
    }
    Ok(Run {
        pictures: stacks.iter().map(|stack| stack.members.len()).sum(),
        calls_saved: stacks.iter().map(|stack| stack.members.len() - 1).sum(),
        similarity_checks: checks.len(),
        stacks,
        made,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn still(id: &str, seconds: i64, camera: Option<&str>, name: &str) -> Still {
        let base = NaiveDate::from_ymd_opt(2025, 6, 1).unwrap().and_hms_opt(12, 0, 0).unwrap();
        Still {
            id: id.into(),
            taken: base + chrono::Duration::milliseconds(seconds),
            camera: camera.map(str::to_owned),
            name: name.into(),
            favourite: false,
            group: Default::default(),
        }
    }

    #[test]
    fn bursts_join_at_once_series_need_the_gallery_and_streams_stay_apart() {
        let stills = vec![
            still("a", 0, Some("Phone"), "IMG_1.JPG"),
            still("b", 1500, Some("Phone"), "IMG_2.JPG"),
            still("c", 6000, Some("Phone"), "IMG_3.JPG"),
            still("d", 60_000, Some("Phone"), "IMG_4.JPG"),
            still("e", 700, Some("Other"), "DSC_1.JPG"),
            still("f", 0, None, "camphoto_1.jpg"),
            still("g", 3000, None, "camphoto_2.jpg"),
            still("h", 3500, None, "holiday.jpg"),
        ];
        let found = candidates(&stills);
        let rules: Vec<(&str, &str, Rule)> = found.iter().map(|candidate| (candidate.first.as_str(), candidate.second.as_str(), candidate.rule)).collect();
        assert_eq!(rules, [("a", "b", Rule::Burst), ("b", "c", Rule::Series), ("f", "g", Rule::CameraLessSeries)]);
        // The Gallery confirms b-c, not f-g.
        let joined: Vec<Candidate> = found.into_iter().filter(|candidate| candidate.first != "f").collect();
        let stacks = propose(&stills, &joined, &[vec!["d".into(), "h".into()]]);
        assert_eq!(stacks.len(), 2);
        assert_eq!(stacks[0].members, ["a", "b", "c"]);
        assert_eq!(stacks[0].rules, [Rule::Burst, Rule::Series].into_iter().collect());
        assert_eq!(stacks[1].members, ["h", "d"], "the earlier one leads");
    }

    #[test]
    fn different_albums_or_folders_never_stack_and_a_favourite_leads() {
        let mut stills = vec![still("a", 0, Some("Phone"), "1.jpg"), still("b", 500, Some("Phone"), "2.jpg"), still("c", 900, Some("Phone"), "3.jpg")];
        stills[2].group.0.insert("album".into());
        stills[1].favourite = true;
        let found = candidates(&stills);
        assert_eq!(found.len(), 1, "c is in an album the others are not in");
        let stacks = propose(&stills, &found, &[vec!["a".into(), "c".into()]]);
        assert_eq!(stacks.len(), 1);
        assert_eq!(stacks[0].members, ["b", "a"], "the favourite first, then by time");
    }
}
