use crate::types::{Category, truncate};

pub const MAX_QUERY_BYTES: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    Help,
    /// Anything that is no command: it is answered with how to save and find.
    Hello,
    Recent,
    Stats,
    Web,
    Places(Option<String>),
    Send(i64),
    Info(i64),
    /// The next page of the list that was sent last.
    More,
    /// By its number in that list. Not advertised: cards have a button, but a
    /// computer shows no cards.
    Pick(usize),
    Delete(i64),
    Recat(i64, Category),
    UnknownCategory(String),
    Category(Category),
    Usage(&'static str),
    /// Delete everything about this person; false only asks whether they are sure.
    Forget(bool),
    Search(String),
}

/// "12" or "#12".
pub fn parse_id(s: &str) -> Option<i64> {
    let digits = s.strip_prefix('#').unwrap_or(s);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|id| *id > 0)
}

/// The city in "places goa" or "places in new delhi". `None` when the words read
/// as a sentence, such as "places to eat in goa".
fn city(words: &[&str]) -> Option<String> {
    const NOT_IN_A_CITY: [&str; 24] = [
        "to", "in", "for", "of", "near", "at", "the", "a", "an", "with", "that", "eat", "visit",
        "see", "go", "and", "or", "from", "on", "by", "me", "my", "i", "where",
    ];
    let words = match words {
        [first, rest @ ..] if first.eq_ignore_ascii_case("in") => rest,
        _ => words,
    };
    let plain = (1..=3).contains(&words.len())
        && words
            .iter()
            .all(|w| !NOT_IN_A_CITY.contains(&w.to_lowercase().as_str()));
    plain.then(|| words.join(" "))
}

/// Commands are exact, and only "find" starts a search. The rest is talk.
/// `folders` are the ones this person has of their own.
pub fn parse(text: &str, folders: &[Category]) -> Command {
    let own = |name: &str| {
        let mut folders = folders.iter().copied();
        folders.find(|f| f.as_str().eq_ignore_ascii_case(name))
    };
    let named = |name: &str| Category::named(name).or_else(|| own(name));
    let text = text.trim();
    let body = text.strip_prefix('/').unwrap_or(text);
    let words: Vec<&str> = body.split_whitespace().collect();
    let Some((first, args)) = words.split_first() else {
        return Command::Help;
    };
    let one_id = |make: fn(i64) -> Command, usage: &'static str| match args {
        [] => Command::Usage(usage),
        [id] => parse_id(id).map_or(Command::Hello, make),
        _ => Command::Hello,
    };

    match (first.to_lowercase().trim_end_matches(':'), args) {
        ("help", []) => Command::Help,
        ("find" | "search", []) => {
            Command::Usage("Type find and what you remember, like find momos in delhi.")
        }
        ("find" | "search", _) => {
            let words = args.join(" ");
            match Category::parse(&words).or_else(|| own(&words)) {
                Some(category) => Command::Category(category),
                None => Command::Search(truncate(&words, MAX_QUERY_BYTES).to_string()),
            }
        }
        ("more" | "next", []) => Command::More,
        ("show", [more]) if more.eq_ignore_ascii_case("more") => Command::More,
        ("recent", []) => Command::Recent,
        ("stats", []) => Command::Stats,
        ("web", []) => Command::Web,
        ("forget", [me]) if me.eq_ignore_ascii_case("me") => Command::Forget(false),
        ("forget", [me, yes])
            if me.eq_ignore_ascii_case("me") && yes.eq_ignore_ascii_case("yes") =>
        {
            Command::Forget(true)
        }
        ("places", []) => Command::Places(None),
        ("places", _) => city(args).map_or(Command::Hello, |c| Command::Places(Some(c))),
        ("send", _) => one_id(Command::Send, "Use: send <number>"),
        ("info", _) => one_id(Command::Info, "Use: info <number>"),
        ("delete", _) => one_id(Command::Delete, "Use: delete <number>"),
        ("recat", []) => Command::Usage("Use: recat <number> <category>"),
        ("recat", [id]) if parse_id(id).is_some() => {
            Command::Usage("Use: recat <number> <category>")
        }
        ("recat", [id, name @ ..]) => {
            let name = name.join(" ");
            match (parse_id(id), named(&name)) {
                (Some(id), Some(category)) => Command::Recat(id, category),
                (Some(_), None) => Command::UnknownCategory(name),
                (None, _) => Command::Hello,
            }
        }
        (word, []) => match named(word) {
            Some(category) => Command::Category(category),
            None if word.len() <= 2 && word.parse::<usize>().is_ok_and(|n| n > 0) => {
                word.parse().map_or(Command::Hello, Command::Pick)
            }
            None if word.starts_with('#') => parse_id(word).map_or(Command::Hello, Command::Info),
            None => Command::Hello,
        },
        _ => named(&words.join(" ")).map_or(Command::Hello, Command::Category),
    }
}

/// What to type to ask the same again, for the commands that answer with a list.
pub fn repeat(command: &Command) -> Option<String> {
    Some(match command {
        Command::Recent => "recent".to_string(),
        Command::Category(category) => category.as_str().to_string(),
        Command::Places(Some(city)) => format!("places {city}"),
        Command::Search(query) => format!("find {query}"),
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Command {
        super::parse(text, &[])
    }

    fn search(s: &str) -> Command {
        Command::Search(s.to_string())
    }

    #[test]
    fn commands() {
        assert_eq!(parse("help"), Command::Help);
        assert_eq!(parse(" /HELP "), Command::Help);
        assert_eq!(parse(""), Command::Help);
        assert_eq!(parse("Recent"), Command::Recent);
        for text in [
            "/find best momos",
            "Search best momos",
            "find  best momos",
            "Find: best momos",
        ] {
            assert_eq!(parse(text), search("best momos"));
        }
        assert_eq!(parse("/find food"), Command::Category(Category::Food));
        assert_eq!(parse("stats"), Command::Stats);
        assert_eq!(parse("Web"), Command::Web);
        assert_eq!(parse("places"), Command::Places(None));
        assert_eq!(
            parse("places New Delhi"),
            Command::Places(Some("New Delhi".into()))
        );
        assert_eq!(parse("Places in Goa"), Command::Places(Some("Goa".into())));
        assert_eq!(parse("send #12"), Command::Send(12));
        assert_eq!(parse("/info 3"), Command::Info(3));
        assert_eq!(parse("#3"), Command::Info(3));
        assert_eq!(parse("3"), Command::Pick(3));
        assert_eq!(parse("10"), Command::Pick(10));
        assert_eq!(parse("DELETE 4"), Command::Delete(4));
        assert_eq!(
            parse("recat #4 Travel"),
            Command::Recat(4, Category::Travel)
        );
        assert_eq!(
            parse("recat 4 eats"),
            Command::UnknownCategory("eats".into())
        );
        assert_eq!(parse("Food"), Command::Category(Category::Food));
        assert_eq!(parse("/travel"), Command::Category(Category::Travel));
        for text in ["bikes", "Bike", "cars", "bikes & cars", "find bikes & cars"] {
            assert_eq!(parse(text), Command::Category(Category::Bikes), "{text}");
        }
        for text in ["bucket", "Bucket list", "find bucket list"] {
            assert_eq!(parse(text), Command::Category(Category::Bucket), "{text}");
        }
        assert_eq!(
            parse("recat 4 bucket list"),
            Command::Recat(4, Category::Bucket)
        );
        assert_eq!(parse("find car"), Command::Search("car".into()));
        assert_eq!(parse("bikes are great"), Command::Hello);
        for text in ["missed", "Missed this"] {
            assert_eq!(parse(text), Command::Category(Category::Missed));
        }
        assert_eq!(parse("Forget me"), Command::Forget(false));
        assert_eq!(parse("forget me yes"), Command::Forget(true));
    }

    #[test]
    fn a_list_can_be_asked_for_again() {
        for text in ["more", "Show more", "/next"] {
            assert_eq!(parse(text), Command::More, "{text}");
        }
        for text in [
            "recent",
            "food",
            "missed this",
            "bucket list",
            "places new delhi",
            "find best momos",
            "find more momos",
        ] {
            let command = parse(text);
            let again = repeat(&command).unwrap();
            assert_eq!(parse(&again), command, "{text} as {again}");
        }
        assert_eq!(repeat(&Command::Help), None);
    }

    #[test]
    fn incomplete_commands_explain_themselves() {
        for text in ["send", "info", "delete", "recat", "recat 4", "/find"] {
            assert!(matches!(parse(text), Command::Usage(_)), "{text}");
        }
    }

    #[test]
    fn only_find_starts_a_search() {
        for text in [
            "hi",
            "/start",
            "ok thanks",
            "momos",
            "web design",
            "more momos",
            "forget me not flowers",
            "0",
            "places to eat in goa",
            "send me to bali reels",
            "send bali",
            "delete food",
            "info session on rust",
            "recent food reels",
            "help me cook",
            "recat the thing please",
            "chowmein",
            "1947",
            "#travel",
            "delete -1",
            "delete 0",
            "delete 99999999999999999999",
            "चाउमीन 🍜",
        ] {
            assert_eq!(parse(text), Command::Hello, "{text}");
            let command = parse(&format!("find {text}"));
            assert_eq!(command, search(text), "find {text}");
        }
    }

    #[test]
    fn long_text_is_cut_safely() {
        let text = format!("find {}", "🍜".repeat(200));
        let Command::Search(q) = parse(&text) else {
            panic!("not a search")
        };
        assert!(q.len() <= MAX_QUERY_BYTES);
    }

    #[test]
    fn a_folder_of_their_own_is_a_command_too() {
        let pets = Category::own("pets").unwrap();
        for text in ["pets", "Pets", "find pets"] {
            assert_eq!(
                super::parse(text, &[pets]),
                Command::Category(pets),
                "{text}"
            );
        }
        assert_eq!(
            super::parse("recat 4 pets", &[pets]),
            Command::Recat(4, pets)
        );
        assert_eq!(
            parse("recat 4 pets"),
            Command::UnknownCategory("pets".into())
        );
        assert_eq!(parse("pets"), Command::Hello);
    }
}
