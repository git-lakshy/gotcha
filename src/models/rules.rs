//! Keyword rules, used without an API key and as the fallback for a refusal.

use async_trait::async_trait;

use super::{Extractor, sanitize};
use crate::{
    db::text::searchable,
    error::StageError,
    types::{Category, ExtractedPlace, Extraction, ExtractionInput, truncate},
};

#[derive(Debug, Clone, Copy, Default)]
pub struct Rules;

#[async_trait]
impl Extractor for Rules {
    async fn extract(&self, input: ExtractionInput<'_>) -> Result<Extraction, StageError> {
        Ok(analyze(input))
    }
}

const CATEGORIES: &[(Category, &str)] = &[
    (
        Category::Food,
        "food,foodie,foodporn,streetfood,recipe,recipes,cook,cooking,restaurant,cafe,dhaba,eat,eats,\
         eating,tasty,delicious,yummy,dish,breakfast,lunch,dinner,snack,dessert,chai,coffee,thali,\
         chaat,biryani,pizza,burger,momos,momo,chowmein,chow mein,noodles,noodle,pasta,dosa,idli,\
         samosa,golgappa,panipuri,pani puri,paneer,chicken,mutton,cake,icecream,ice cream,sweets,\
         mithai,khana,खाना,चाउमीन,मोमो,मोमोज,रेसिपी,स्वाद,बिरयानी,चाय",
    ),
    // Before travel, which its words often come with.
    (
        Category::Bucket,
        "bucketlist,bucket list,once in a lifetime,skydiving,sky diving,scuba,scuba diving,\
         snorkeling,snorkelling,bungee,bungee jumping,paragliding,parasailing,hot air balloon,\
         northern lights,aurora,rafting,surfing,zipline,festival,concert",
    ),
    (
        Category::Bikes,
        "bike,bikes,biker,bikers,motorcycle,motorcycles,motorbike,superbike,two wheeler,scooter,\
         scooty,royal enfield,ktm,yamaha,ducati,harley,kawasaki,triumph,hayabusa,riding gear,\
         helmet,bicycle,cycling,car,cars,suv,sedan,supercar,horsepower,test drive,बाइक,\
         मोटरसाइकिल,गाड़ी,कार",
    ),
    (
        Category::Travel,
        "travel,traveller,traveler,travelgram,trip,tour,tourism,tourist,itinerary,visit,explore,\
         wanderlust,vacation,holiday,trek,trekking,hike,hiking,beach,mountains,mountain,waterfall,\
         temple,fort,palace,museum,hotel,resort,homestay,hostel,flight,flights,visa,passport,\
         roadtrip,road trip,destination,sightseeing,ghumna,yatra,घूमना,यात्रा,मंदिर,पहाड़",
    ),
    (
        Category::Shopping,
        "shopping,shop,store,sale,discount,deal,deals,offer,haul,outfit,fashion,clothes,dress,\
         saree,kurta,shoes,sneakers,jewellery,jewelry,thrift,market,bazaar,bazar,wholesale,price,\
         buy,amazon,flipkart,meesho,myntra,unboxing,ootd,makeup,skincare,hairstyle,haircut,\
         mehndi,perfume,खरीदारी,बाज़ार",
    ),
    (
        Category::Home,
        "home decor,homedecor,decor,interior,interiors,interior design,furniture,room makeover,\
         renovation,declutter,organising,organizing,cleaning,diy,craft,crafts,gardening,garden,\
         houseplants,plants,balcony,sofa",
    ),
    (
        Category::Fitness,
        "fitness,workout,gym,exercise,exercises,yoga,pilates,running,cardio,abs,muscle,protein,\
         bodybuilding,weightloss,weight loss,fatloss,fat loss,calisthenics,stretching,squat,\
         squats,deadlift,योग,कसरत",
    ),
    (
        Category::Tech,
        "tech,technology,gadget,gadgets,iphone,android,smartphone,laptop,software,hardware,app,\
         apps,coding,programming,developer,ai,chatgpt,python,javascript,rust,linux,computer,\
         keyboard,headphones,earbuds,camera,robot",
    ),
    (
        Category::Learning,
        "learn,learning,tutorial,howto,how to,lesson,course,study,exam,education,science,history,\
         maths,math,english,grammar,vocabulary,interview,career,resume,finance,investing,\
         productivity,book,books,facts,explained,tips,पढ़ाई",
    ),
    (
        Category::Entertainment,
        "comedy,funny,meme,memes,dance,dancing,song,songs,music,singer,movie,movies,film,cinema,\
         series,trailer,prank,standup,bollywood,hollywood,anime,gaming,gameplay,cricket,football,\
         गाना,फिल्म,मज़ेदार",
    ),
];

/// Signs of a travel reel too weak to outvote anything: a biryani stall can be a
/// "hidden gem" too. Counted only when no category has a word of its own.
const WEAK_TRAVEL: &str = "unexplored,hidden place,hidden places,hidden gem,hidden gems,offbeat,\
     off beat,scenic,hill station,getaway,island,valley,viewpoint,view point,sunset point,\
     backwaters";

/// Spellings and translations of one thing: finding any adds all of them.
const SYNONYMS: &[&str] = &[
    "chowmein,chow mein,noodles,chowmin,चाउमीन,चाउमिन,नूडल्स",
    "momos,momo,dumplings,dumpling,मोमो,मोमोज,मोमोस",
    "golgappa,golgappe,pani puri,panipuri,puchka,gupchup,गोलगप्पा,गोलगप्पे,पानी पूरी,पुचका",
    "chai,tea,चाय",
    "coffee,cafe,कॉफी",
    "biryani,biriyani,बिरयानी,बिरियानी",
    "paneer,cottage cheese,पनीर",
    "chaat,street food,streetfood,चाट",
    "mithai,sweets,dessert,मिठाई",
    "khana,food,खाना",
    "dhaba,restaurant,eatery,ढाबा",
    "icecream,ice cream,kulfi,आइसक्रीम,कुल्फी",
    "mandir,temple,मंदिर,मन्दिर",
    "kila,qila,fort,किला,क़िला",
    "pahad,pahadi,mountains,mountain,पहाड़",
    "jharna,waterfall,झरना",
    "ghumna,travel,trip,घूमना,यात्रा",
    "trek,trekking,hike,hiking,ट्रेक",
    "bazaar,bazar,market,बाज़ार,बाजार",
    "kapde,clothes,outfit,fashion,कपड़े",
    "gym,workout,exercise,कसरत,जिम",
    "yoga,योग",
    "bike,motorcycle,motorbike,बाइक,मोटरसाइकिल",
    "car,cars,गाड़ी,कार",
    "phone,mobile,smartphone,फोन,फ़ोन,मोबाइल",
    "movie,film,cinema,फिल्म,फ़िल्म",
    "gaana,song,music,गाना,गाने",
];

const NOISE_TAGS: &[&str] = &[
    "reel",
    "reels",
    "reelsinstagram",
    "reelitfeelit",
    "instareels",
    "instagram",
    "instagood",
    "viral",
    "viralreels",
    "viralvideo",
    "trending",
    "trendingreels",
    "fyp",
    "foryou",
    "foryoupage",
    "explore",
    "explorepage",
    "like",
    "follow",
    "share",
];

const COUNTRIES: &[&str] = &[
    "india",
    "nepal",
    "bhutan",
    "sri lanka",
    "thailand",
    "vietnam",
    "indonesia",
    "japan",
    "china",
    "singapore",
    "malaysia",
    "maldives",
    "uae",
    "turkey",
    "france",
    "italy",
    "spain",
    "germany",
    "switzerland",
    "uk",
    "england",
    "usa",
    "united states",
    "canada",
    "australia",
];

const MAX_TEXT: usize = 20_000;
const MAX_SUMMARY: usize = 200;

/// Devanagari vowel signs and joiners are part of a word, though not all of
/// them count as alphanumeric.
fn is_word_char(c: char) -> bool {
    c.is_alphanumeric()
        || matches!(c, '\u{0900}'..='\u{0963}' | '\u{0966}'..='\u{097f}' | '\u{200c}' | '\u{200d}')
}

/// Lowercase words separated and surrounded by single spaces, so that
/// `contains(" phrase ")` only matches whole words.
fn words(text: &str) -> String {
    let lower = searchable(truncate(text, MAX_TEXT)).to_lowercase();
    let mut out = String::from(" ");
    for word in lower.split(|c| !is_word_char(c)).filter(|w| !w.is_empty()) {
        out.push_str(word);
        out.push(' ');
    }
    out
}

fn contains(haystack: &str, phrase: &str) -> bool {
    haystack.contains(&format!(" {} ", searchable(phrase.trim())))
}

fn categorise(primary: &str, speech: &str) -> Category {
    let mut best = (Category::Missed, 0usize);
    for (category, list) in CATEGORIES {
        // What the author wrote counts double what was said in the audio.
        let score: usize = list
            .split(',')
            .map(|w| 2 * usize::from(contains(primary, w)) + usize::from(contains(speech, w)))
            .sum();
        if score > best.1 {
            best = (*category, score);
        }
    }
    let weak = |w: &str| contains(primary, w) || contains(speech, w);
    if best.1 == 0 && WEAK_TRAVEL.split(',').any(weak) {
        return Category::Travel;
    }
    best.0
}

fn hashtags(text: &str) -> impl Iterator<Item = String> {
    truncate(text, MAX_TEXT)
        .split('#')
        .skip(1)
        .map(|rest| {
            rest.chars()
                .take_while(|c| is_word_char(*c) || *c == '_')
                .collect::<String>()
                .to_lowercase()
        })
        .filter(|t| !t.is_empty() && !NOISE_TAGS.contains(&t.as_str()))
}

const CONNECTORS: &[&str] = &[
    "at", "by", "with", "from", "in", "of", "to", "via", "on", "for", "and", "&", "ft", "ft.",
    "feat", "feat.", "follow", "cc", "-", "|", ":", "\u{2013}", "\u{2014}", "x", "@",
];

fn is_connector(word: &str) -> bool {
    CONNECTORS.contains(&word.to_lowercase().as_str())
}

fn is_mention(word: &str) -> bool {
    word.trim_start_matches(['(', '[', '{', '"', '\''])
        .strip_prefix('@')
        .is_some_and(|name| name.chars().any(char::is_alphanumeric))
}

fn is_tag_or_link(word: &str) -> bool {
    word.starts_with('#') || word.starts_with("http")
}

fn drop_connectors(kept: &mut Vec<String>, line_start: usize) {
    while kept.len() > line_start && kept.last().is_some_and(|w| is_connector(w)) {
        kept.pop();
    }
}

fn prose(text: &str, places: bool) -> String {
    let mut kept: Vec<String> = Vec::new();
    for line in truncate(text, MAX_TEXT).lines() {
        let cut = !places && line.contains('📍');
        let line = if places {
            line.replace('📍', " ")
        } else {
            line.split('📍').next().unwrap_or_default().to_string()
        };
        let tokens: Vec<&str> = line.split_whitespace().collect();
        let start = kept.len();
        for (i, &word) in tokens.iter().enumerate() {
            if is_tag_or_link(word) {
                continue;
            }
            if !is_mention(word) {
                kept.push(word.to_string());
                continue;
            }
            // Nothing but other names follows: drop them and what led to them.
            let trailing = tokens.iter().skip(i).all(|w| {
                is_mention(w)
                    || is_tag_or_link(w)
                    || is_connector(w)
                    || !w.chars().any(char::is_alphanumeric)
            });
            if trailing {
                drop_connectors(&mut kept, start);
                let last_word = tokens.last().copied().unwrap_or(word);
                let end = last_word.chars().last().filter(|c| ".!?।".contains(*c));
                if let (Some(end), true) = (end, kept.len() > start)
                    && let Some(last) = kept.last_mut()
                {
                    last.push(end);
                }
                break;
            }
            // In mid-sentence the name is part of what is being said.
            kept.push(word.replacen('@', "", 1));
        }
        if cut {
            drop_connectors(&mut kept, start);
        }
    }
    kept.join(" ")
}

fn summarise(text: &str, places: bool) -> String {
    let prose = prose(text, places);
    if prose.len() <= MAX_SUMMARY {
        return prose;
    }
    let head = truncate(&prose, MAX_SUMMARY);
    let sentence = head
        .char_indices()
        .filter(|(_, c)| matches!(c, '.' | '!' | '?' | '।'))
        .map(|(i, c)| i + c.len_utf8())
        .next_back()
        .filter(|end| *end > MAX_SUMMARY / 3);
    let end = sentence.or_else(|| head.rfind(' ')).unwrap_or(head.len());
    head.get(..end).unwrap_or(head).trim_end().to_string()
}

fn parse_place(after_marker: &str) -> Option<ExtractedPlace> {
    let mut line = after_marker
        .split(['#', '@', '|', '•', '(', '📍', '\u{2013}', '\u{2014}'])
        .next()?
        .split(" - ")
        .next()?
        .trim_start_matches([':', '-', ' ', '\u{fe0f}'])
        .trim();
    for label in ["location:", "address:", "place:"] {
        if line
            .get(..label.len())
            .is_some_and(|p| p.eq_ignore_ascii_case(label))
        {
            line = line.get(label.len()..)?.trim();
        }
    }
    let lower = words(line);
    let pointer = ["in bio", "in comments", "in comment", "in caption", "link"]
        .iter()
        .any(|p| contains(&lower, p));
    if pointer || line.contains("http") || line.len() > 160 {
        return None;
    }
    let mut parts: Vec<&str> = line
        .split(',')
        .map(|p| p.trim_matches(|c: char| !is_word_char(c) && c != ')'))
        .filter(|p| !p.is_empty())
        .collect();
    let name = (!parts.is_empty()).then(|| parts.remove(0))?;
    if !name.chars().any(char::is_alphabetic) {
        return None;
    }
    let country = parts
        .last()
        .filter(|p| COUNTRIES.contains(&p.to_lowercase().as_str()))
        .map(|p| p.to_string());
    if country.is_some() {
        parts.pop();
    }
    // Postcodes are not towns.
    let city = parts
        .iter()
        .rev()
        .find(|p| p.chars().any(char::is_alphabetic))
        .map(|p| p.to_string());
    Some(ExtractedPlace {
        name: name.to_string(),
        city,
        country,
    })
}

/// Only lines marked with 📍 name a place; anything else would be a guess.
fn places(text: &str) -> impl Iterator<Item = ExtractedPlace> {
    truncate(text, MAX_TEXT)
        .lines()
        .filter_map(|line| line.split_once('📍'))
        .filter_map(|(_, after)| parse_place(after))
}

pub(super) fn analyze(input: ExtractionInput<'_>) -> Extraction {
    let primary = words(&format!("{}\n{}", input.caption, input.note));
    let speech = words(input.transcript);
    let everything = format!("{primary}{speech}");

    let mut keywords = Vec::new();
    let mut topics = Vec::new();
    for group in SYNONYMS {
        if let Some(found) = group.split(',').find(|w| contains(&everything, w)) {
            topics.push(found.to_string());
            keywords.extend(group.split(',').map(str::to_string));
        }
    }

    let mut tags: Vec<String> = hashtags(input.caption)
        .chain(hashtags(input.note))
        .collect();
    tags.extend(topics);

    let sources = [input.caption, input.note, input.transcript];
    // A list of addresses describes a reel only when there is nothing else.
    let summary = [false, true]
        .into_iter()
        .flat_map(|places| sources.into_iter().map(move |s| summarise(s, places)))
        .find(|s| !s.is_empty())
        .unwrap_or_default();

    sanitize(Extraction {
        category: categorise(&primary, &speech),
        title: String::new(),
        summary,
        tags,
        keywords,
        places: places(input.caption).chain(places(input.note)).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(caption: &str, transcript: &str) -> Extraction {
        analyze(ExtractionInput {
            caption,
            note: "",
            transcript,
            frames: &[],
            folders: &[],
        })
    }

    #[test]
    fn categories() {
        for (caption, category) in [
            ("Best chow mein in town!", Category::Food),
            ("A 3 day trip to the mountains", Category::Travel),
            ("Thrift haul from the market", Category::Shopping),
            ("Full body workout at the gym", Category::Fitness),
            ("This laptop is wild", Category::Tech),
            ("Grammar lesson for your exam", Category::Learning),
            ("so funny 😂 #comedy", Category::Entertainment),
            ("BMW K1300R motorcycle review", Category::Bikes),
            ("Test drive of the new SUV", Category::Bikes),
            ("Paragliding in Bir, what a trip", Category::Bucket),
            ("Balcony garden with ten plants", Category::Home),
            ("Skincare for summer", Category::Shopping),
            ("दिल्ली के मोमोज", Category::Food),
            ("", Category::Missed),
        ] {
            assert_eq!(run(caption, "").category, category, "{caption}");
        }
    }

    #[test]
    fn words_are_matched_whole() {
        // "art", "eat" and "ai" hide inside these.
        let out = run("Start of a great chair, rainy capital", "");
        assert_eq!(out.category, Category::Missed);
        assert!(out.keywords.is_empty(), "{:?}", out.keywords);
    }

    #[test]
    fn synonyms_hashtags_and_speech() {
        let out = run(
            "Street CHOWMEIN 🍜 #DelhiFood #viral #reels",
            "yeh momos bhi try karo",
        );
        for word in ["noodles", "chow mein", "dumplings"] {
            assert!(out.keywords.contains(&word.to_string()), "{word}");
        }
        assert!(out.tags.contains(&"delhifood".to_string()));
        assert!(out.tags.contains(&"chowmein".to_string()));
        assert!(!out.tags.contains(&"viral".to_string()));
        assert_eq!(out.category, Category::Food);
    }

    #[test]
    fn summary_is_short_prose() {
        let out = run("Great cafe! #food @someone https://x.example/a", "");
        assert_eq!(out.summary, "Great cafe!");
        let long = format!("{} End. {}", "word ".repeat(20), "बहुत ".repeat(100));
        let out = run(&long, "");
        assert!(out.summary.ends_with("End."), "{}", out.summary);
        assert!(run(&"é".repeat(5000), "").summary.len() <= MAX_SUMMARY);
        assert_eq!(run("#only #tags", "spoken words").summary, "spoken words");
    }

    #[test]
    fn places_come_only_from_markers() {
        assert!(
            run("We loved Manali and Goa", "📍 Spoken Cafe")
                .places
                .is_empty()
        );
        let out = run(
            "Yum\n📍 Sharma Chaat Bhandar, Chandni Chowk, Delhi 110006, India 🔥\n\
             📍Location: Cafe Blue - near metro #food\n📍 link in bio\n📍\n📍 12345",
            "",
        );
        assert_eq!(
            out.places,
            vec![
                ExtractedPlace {
                    name: "Sharma Chaat Bhandar".into(),
                    city: Some("Delhi 110006".into()),
                    country: Some("India".into()),
                },
                ExtractedPlace {
                    name: "Cafe Blue".into(),
                    city: None,
                    country: None,
                },
            ]
        );
    }

    #[test]
    fn hostile_text_does_not_panic() {
        let nasty = "📍,,,\u{0}#\u{202e}📍:-- ,a".repeat(5000);
        let out = run(&nasty, &nasty);
        assert!(out.places.len() <= 10);
    }

    #[tokio::test]
    async fn is_an_extractor() {
        let input = ExtractionInput {
            caption: "gym",
            note: "",
            transcript: "",
            frames: &[],
            folders: &[],
        };
        let out = Rules.extract(input).await.unwrap();
        assert_eq!(out.category, Category::Fitness);
    }

    #[test]
    fn faint_travel_signs_never_outvote_a_subject() {
        assert_eq!(
            run("Hidden and unexplored place of TamilNadu", "").category,
            Category::Travel
        );
        for caption in [
            "Hidden gem! Best biryani in town",
            "offbeat cafe in the valley",
            "unexplored momos",
        ] {
            assert_eq!(run(caption, "").category, Category::Food, "{caption}");
        }
    }

    #[test]
    fn devanagari_dishes_get_their_latin_names() {
        for (caption, word) in [
            ("दिल्ली के मशहूर मोमो", "momos"),
            ("गरम चाट", "chaat"),
            ("पनीर टिक्का", "paneer"),
            ("सरोजिनी बाजार", "market"),
        ] {
            let out = run(caption, "");
            assert!(out.keywords.contains(&word.to_string()), "{caption} {word}");
        }
    }

    #[test]
    fn summaries_leave_out_addresses_and_dangling_words() {
        let summary = |caption: &str| run(caption, "").summary;
        assert_eq!(
            summary("Grilled over charcoal at @joe_bbq 🔥 #bbq"),
            "Grilled over charcoal"
        );
        assert_eq!(summary("Video by @a and @b."), "Video.");
        assert_eq!(summary("thanks @sam for the tip"), "thanks sam for the tip");
        assert_eq!(
            summary("Best kebabs\n📍 Karim's, Delhi\nGo early"),
            "Best kebabs Go early"
        );
        assert_eq!(summary("Momos at 📍 Majnu ka Tila"), "Momos");
        assert_eq!(summary("📍 Cafe Blue, Delhi"), "Cafe Blue, Delhi");
        assert_eq!(run("📍 Cafe Blue", "so calm").summary, "so calm");
    }
}
