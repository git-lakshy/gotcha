//! The models that make sense of a reel: what they are asked, and which of them
//! gets the next one.

mod chat;
mod claude;
pub mod gemini;
pub(crate) mod prompt;
pub mod routes;
mod rules;
mod server;
pub mod speech;

use std::{collections::HashSet, sync::Arc};

use async_trait::async_trait;

use crate::{
    config::{Config, LlmProvider},
    defang::defang,
    error::StageError,
    types::{ExtractedPlace, Extraction, ExtractionInput, truncate},
};

#[async_trait]
pub trait Extractor: Send + Sync {
    /// The result is already sanitised: see `sanitize`.
    async fn extract(&self, input: ExtractionInput<'_>) -> Result<Extraction, StageError>;
}

pub fn build_extractor(
    provider: &LlmProvider,
    config: &Config,
) -> anyhow::Result<Arc<dyn Extractor>> {
    Ok(match (provider, &config.workers_ai) {
        (LlmProvider::Anthropic, _) => Arc::new(claude::ClaudeExtractor::new(config)?),
        (LlmProvider::Cloudflare, Some(cloud)) => Arc::new(chat::ChatModel::workers_ai(cloud)?),
        (LlmProvider::Local, _) => Arc::new(chat::ChatModel::new(config)?),
        (LlmProvider::Heuristic, _) => Arc::new(rules::Rules),
        (LlmProvider::Cloudflare, None) | (LlmProvider::Gemini, _) => {
            anyhow::bail!("{} has no key set", provider.name())
        }
    })
}

const MAX_TITLE: usize = 60;
const MAX_SUMMARY: usize = 600;
const MAX_TAGS: usize = 20;
const MAX_TAG: usize = 60;
const MAX_KEYWORDS: usize = 48;
const MAX_KEYWORD: usize = 60;
const MAX_PLACES: usize = 15;
const MAX_PLACE_NAME: usize = 120;
const MAX_REGION: usize = 80;

/// One line of plain text: no control or direction-override characters, no
/// links, single spaces, at most `max` bytes.
fn clean(s: &str, max: usize) -> String {
    let visible: String = s
        .chars()
        .map(|c| {
            if c.is_whitespace() || c.is_control() {
                ' '
            } else {
                c
            }
        })
        .filter(|c| {
            !matches!(c, '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{2069}' | '\u{feff}')
        })
        .collect();
    truncate(&defang(&visible), max).trim_end().to_string()
}

fn clean_words(words: Vec<String>, max_count: usize, max_len: usize) -> Vec<String> {
    let mut seen = HashSet::new();
    words
        .into_iter()
        .filter_map(|w| {
            let lower = w.trim().trim_start_matches('#').to_lowercase();
            let w = clean(&lower, max_len);
            (!w.is_empty() && seen.insert(w.clone())).then_some(w)
        })
        .take(max_count)
        .collect()
}

/// An optional field, where models sometimes write a word for "none".
fn clean_region(s: Option<String>) -> Option<String> {
    let s = clean(&s?, MAX_REGION);
    let none = ["", "null", "none", "unknown", "n/a", "-"];
    (!none.contains(&s.to_lowercase().as_str())).then_some(s)
}

pub fn sanitize(extraction: Extraction) -> Extraction {
    let mut seen = HashSet::new();
    let places = extraction
        .places
        .into_iter()
        .filter_map(|p| {
            let name = clean(&p.name, MAX_PLACE_NAME);
            if !name.chars().any(char::is_alphanumeric) {
                return None;
            }
            // "Gokarna, Gokarna" says nothing more than "Gokarna".
            let city = clean_region(p.city).filter(|c| !c.eq_ignore_ascii_case(&name));
            let country = clean_region(p.country);
            let key = (
                name.to_lowercase(),
                city.as_deref().unwrap_or_default().to_lowercase(),
            );
            seen.insert(key).then_some(ExtractedPlace {
                name,
                city,
                country,
            })
        })
        .take(MAX_PLACES)
        .collect();
    Extraction {
        category: extraction.category,
        title: clean(&extraction.title, MAX_TITLE)
            .trim_end_matches('.')
            .to_string(),
        summary: clean(&extraction.summary, MAX_SUMMARY),
        tags: clean_words(extraction.tags, MAX_TAGS, MAX_TAG),
        keywords: clean_words(extraction.keywords, MAX_KEYWORDS, MAX_KEYWORD),
        places,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Category;

    fn place(name: &str, city: Option<&str>) -> ExtractedPlace {
        ExtractedPlace {
            name: name.into(),
            city: city.map(Into::into),
            country: Some("N/A".into()),
        }
    }

    #[test]
    fn bounds_and_cleans_every_field() {
        let mut tags = vec!["#Food".into(), "food".into(), "  ".into(), "a\u{0}b".into()];
        tags.extend((0..100).map(|i| format!("t{i}")));
        let out = sanitize(Extraction {
            category: Category::Food,
            title: String::new(),
            summary: format!("line\none\u{202e}\t {}", "मोमो ".repeat(500)),
            tags,
            keywords: vec!["x".repeat(1000), "Chow  Mein".into(), "#".into()],
            places: (0..30)
                .map(|i| place(&format!("p{i}"), Some(" ")))
                .chain([place("", None)])
                .collect(),
        });
        assert!(out.summary.starts_with("line one मोमो"));
        assert!(out.summary.len() <= MAX_SUMMARY);
        assert_eq!(out.tags.len(), MAX_TAGS);
        assert_eq!(&out.tags[..2], ["food", "a b"]);
        assert_eq!(out.keywords, ["x".repeat(MAX_KEYWORD), "chow mein".into()]);
        assert_eq!(out.places.len(), MAX_PLACES);
        assert_eq!(
            (&out.places[0].city, &out.places[0].country),
            (&None, &None)
        );
    }

    #[test]
    fn duplicate_and_empty_places_are_dropped() {
        let out = sanitize(Extraction {
            category: Category::Other,
            title: String::new(),
            summary: String::new(),
            tags: vec![],
            keywords: vec![],
            places: vec![
                place("Cafe", Some("Delhi")),
                place("CAFE", Some("delhi")),
                place("Cafe", Some("Pune")),
                place(" -- ", None),
            ],
        });
        assert_eq!(out.places.len(), 2);
    }

    #[test]
    fn builds_from_config() {
        let config = |pairs: &'static [(&str, &str)]| {
            Config::from_lookup(move |k| pairs.iter().find(|p| p.0 == k).map(|p| p.1.to_string()))
                .unwrap()
        };
        assert!(build_extractor(&LlmProvider::Heuristic, &config(&[])).is_ok());
        assert!(
            build_extractor(
                &LlmProvider::Anthropic,
                &config(&[("ANTHROPIC_API_KEY", "k")])
            )
            .is_ok()
        );
        assert!(
            build_extractor(
                &LlmProvider::Anthropic,
                &config(&[("ANTHROPIC_API_KEY", "k"), ("LLM_EFFORT", "turbo")])
            )
            .is_err()
        );
    }
}
