use std::{
    collections::BTreeSet,
    sync::{Mutex, PoisonError},
};

/// Folders of their own that one person can have beside [`Category::ALL`].
pub const MAX_OWN: usize = 10;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
    Food,
    Travel,
    /// Things to do once: the doing matters more than the place.
    Bucket,
    /// Bikes and cars.
    Bikes,
    /// Clothes and beauty too.
    Shopping,
    Home,
    Fitness,
    Tech,
    Learning,
    Entertainment,
    Other,
    /// Nothing the reel holds says what it is about, or it could not be opened.
    Missed,
    /// One a model made for what fits nowhere else; see [`Category::own`].
    Own(&'static str),
}

impl serde::Serialize for Category {
    fn serialize<S: serde::Serializer>(&self, to: S) -> Result<S::Ok, S::Error> {
        to.serialize_str(self.as_str())
    }
}

/// Names no folder may have: they are commands, or say nothing.
const NOT_A_FOLDER: &[&str] = &[
    "all",
    "any",
    "delete",
    "find",
    "forget",
    "general",
    "hello",
    "help",
    "hey",
    "hi",
    "info",
    "misc",
    "miscellaneous",
    "more",
    "new",
    "next",
    "no",
    "none",
    "null",
    "ok",
    "others",
    "places",
    "random",
    "recat",
    "recent",
    "reel",
    "reels",
    "search",
    "send",
    "show",
    "stats",
    "stuff",
    "thanks",
    "unknown",
    "various",
    "video",
    "videos",
    "web",
    "yes",
];

/// Names stay in memory, so that a category remains small and can be copied.
fn kept(name: String) -> Option<&'static str> {
    static NAMES: Mutex<BTreeSet<&'static str>> = Mutex::new(BTreeSet::new());
    const MOST: usize = 5000;
    let mut names = NAMES.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(known) = names.get(name.as_str()) {
        return Some(known);
    }
    if names.len() >= MOST {
        return None;
    }
    let name: &'static str = Box::leak(name.into_boxed_str());
    names.insert(name);
    Some(name)
}

impl Category {
    pub const ALL: [Category; 12] = [
        Self::Food,
        Self::Travel,
        Self::Bucket,
        Self::Bikes,
        Self::Shopping,
        Self::Home,
        Self::Fitness,
        Self::Tech,
        Self::Learning,
        Self::Entertainment,
        Self::Other,
        Self::Missed,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Food => "food",
            Self::Travel => "travel",
            Self::Bucket => "bucket",
            Self::Bikes => "bikes",
            Self::Shopping => "shopping",
            Self::Home => "home",
            Self::Fitness => "fitness",
            Self::Tech => "tech",
            Self::Learning => "learning",
            Self::Entertainment => "entertainment",
            Self::Other => "other",
            Self::Missed => "missed",
            Self::Own(name) => name,
        }
    }

    /// How a reply names it. It can be typed like that as well.
    pub fn label(self) -> &'static str {
        match self {
            Self::Bucket => "bucket list",
            Self::Bikes => "bikes & cars",
            Self::Missed => "missed this",
            other => other.as_str(),
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        Self::ALL.into_iter().find(|c| {
            [c.as_str(), c.label()]
                .iter()
                .any(|n| n.eq_ignore_ascii_case(s))
        })
    }

    /// Also takes other words for it, where only a category can be meant. A search
    /// for "car" is about cars, not about everything beside them.
    pub fn named(s: &str) -> Option<Self> {
        Self::parse(s).or_else(|| match s.trim().to_lowercase().as_str() {
            "trip" | "trips" | "destinations" | "travel destinations" => Some(Self::Travel),
            "bucketlist" => Some(Self::Bucket),
            "bike" | "motorcycles" | "car" | "cars" | "bikes and cars" => Some(Self::Bikes),
            "clothes" | "fashion" | "style" | "beauty" => Some(Self::Shopping),
            "decor" | "diy" => Some(Self::Home),
            "gym" | "health" => Some(Self::Fitness),
            "fun" | "funny" | "memes" | "games" | "music" => Some(Self::Entertainment),
            _ => None,
        })
    }

    /// The folder of that name, which need not exist yet: one or two plain words.
    /// `None` if it cannot be the name of one.
    pub fn own(name: &str) -> Option<Self> {
        let words: Vec<String> = name.split_whitespace().map(str::to_lowercase).collect();
        let name = words.join(" ");
        if let Some(known) = Self::named(&name) {
            return Some(known);
        }
        let fits = (1..=2).contains(&words.len())
            && (3..=20).contains(&name.len())
            && name.bytes().all(|b| b.is_ascii_lowercase() || b == b' ')
            && !words.iter().any(|w| NOT_A_FOLDER.contains(&w.as_str()));
        fits.then(|| kept(name)).flatten().map(Self::Own)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReelStatus {
    Pending,
    Ready,
    Failed,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Place {
    pub id: i64,
    pub reel_id: i64,
    pub name: String,
    pub city: Option<String>,
    pub country: Option<String>,
    pub lat: Option<f64>,
    pub lon: Option<f64>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Reel {
    pub id: i64,
    /// What its owner calls it: "#3" is the third one they saved.
    pub number: i64,
    pub sender_id: String,
    pub message_id: String,
    pub reel_video_id: Option<String>,
    /// URL from Instagram (often a temporary CDN file) or a link the user pasted.
    pub source_url: Option<String>,
    pub caption: String,
    pub note: String,
    pub transcript: String,
    /// What it is in a few words. Empty for reels from before there were titles.
    pub title: String,
    pub summary: String,
    pub category: Category,
    /// Set when the user chose the category; processing must not overwrite it.
    pub category_locked: bool,
    pub tags: Vec<String>,
    pub keywords: Vec<String>,
    pub places: Vec<Place>,
    /// File paths relative to the data directory.
    pub thumbnail_path: Option<String>,
    pub video_path: Option<String>,
    pub status: ReelStatus,
    /// Unix seconds.
    pub created_at: i64,
}

#[derive(Debug, Clone, Default)]
pub struct NewReel {
    pub sender_id: String,
    pub message_id: String,
    pub attachment_index: u32,
    pub reel_video_id: Option<String>,
    pub source_url: Option<String>,
    pub caption: String,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct Extraction {
    pub category: Category,
    pub title: String,
    pub summary: String,
    pub tags: Vec<String>,
    pub keywords: Vec<String>,
    pub places: Vec<ExtractedPlace>,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ExtractedPlace {
    pub name: String,
    pub city: Option<String>,
    pub country: Option<String>,
}

/// All of it is untrusted.
#[derive(Debug, Clone, Copy)]
pub struct ExtractionInput<'a> {
    pub caption: &'a str,
    pub note: &'a str,
    pub transcript: &'a str,
    pub frames: &'a [Vec<u8>],
    /// The folders of their own that this person has.
    pub folders: &'a [Category],
}

pub fn truncate(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

pub fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_has_a_plain_name() {
        let pets = Category::own(" Pets ").unwrap();
        assert_eq!((pets.as_str(), pets.label()), ("pets", "pets"));
        assert_eq!(Category::own("pets"), Some(pets));
        assert_eq!(Category::parse("pets"), None);
        // What there is already gets no double.
        assert_eq!(Category::own("Bike"), Some(Category::Bikes));
        assert_eq!(Category::own("bucket list"), Some(Category::Bucket));
        for name in [
            "",
            "ab",
            "find pets",
            "help",
            "misc",
            "other stuff",
            "a,b,c",
            "one two three",
            "पालतू",
            "http://x.example",
            "an extremely long name",
        ] {
            assert_eq!(Category::own(name), None, "{name}");
        }
    }
}
