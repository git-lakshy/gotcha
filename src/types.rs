#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    Food,
    Travel,
    Shopping,
    Fitness,
    Tech,
    Learning,
    Entertainment,
    Other,
    /// Nothing the reel holds says what it is about, or it could not be opened.
    Missed,
}

impl Category {
    pub const ALL: [Category; 9] = [
        Self::Food,
        Self::Travel,
        Self::Shopping,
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
            Self::Shopping => "shopping",
            Self::Fitness => "fitness",
            Self::Tech => "tech",
            Self::Learning => "learning",
            Self::Entertainment => "entertainment",
            Self::Other => "other",
            Self::Missed => "missed",
        }
    }

    /// How a reply names it; `as_str` is what a person types.
    pub fn label(self) -> &'static str {
        match self {
            Self::Missed => "missed this",
            other => other.as_str(),
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        Self::ALL
            .into_iter()
            .find(|c| c.as_str().eq_ignore_ascii_case(s))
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

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Extraction {
    pub category: Category,
    /// What it is in a few words.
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
