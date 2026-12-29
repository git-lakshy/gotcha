//! Commands, lists and searches.

use super::*;

#[tokio::test]
async fn commands_are_not_repeated_by_redelivery() {
    let h = harness();
    h.deliver(OWNER, reel("m1", "1", "momos")).await;
    h.work().await;

    assert_eq!(
        h.say("c1", "recat 1 Shopping").await,
        ["#1 is now shopping."]
    );
    assert_eq!(
        h.app.db.get_reel(1).unwrap().unwrap().category,
        Category::Shopping
    );
    assert_eq!(h.say("c2", "delete #1").await, ["Deleted #1."]);
    assert!(h.say("c2", "delete #1").await.is_empty());
    assert_eq!(h.say("c3", "delete 1").await, ["No reel #1."]);
    assert!(h.say("c4", "help").await[0].contains("recent"));
}

#[tokio::test]
async fn replies_carry_no_links_of_a_strangers_choosing() {
    let h = harness();
    let caption = "momos at EVIL.example, www.evil.example/a \u{1F4CD} Evil.Example Cafe, Delhi \
                   https://evil.example/login #evil";
    let mut said = h.deliver(OWNER, reel("m1", "1", caption)).await;
    said.extend(h.say("m2", "find momos").await); // still pending: shows the caption
    said.extend(h.work().await);
    for (mid, text) in [
        ("s1", "momos"),
        ("s2", "info 1"),
        ("s3", "places"),
        ("s4", "places delhi"),
        ("s5", "recent"),
        ("s6", "zzz evil.example"),
        ("s7", "recat 1 evil.example"),
    ] {
        said.extend(h.say(mid, text).await);
    }
    for reply in &said {
        let lower = reply.to_lowercase();
        assert!(
            !lower.contains("evil.example") && !lower.contains("://"),
            "{reply}"
        );
    }
    let stored = h.get(1);
    let kept = format!("{} {:?} {:?}", stored.summary, stored.places, stored.tags);
    assert!(!kept.to_lowercase().contains("evil.example"), "{kept}");
}

#[tokio::test]
async fn a_latin_dish_name_finds_a_devanagari_caption() {
    let h = harness();
    h.deliver(OWNER, reel("m1", "1", "दिल्ली के मशहूर मोमो")).await;
    h.work().await;
    assert!(h.say("s1", "find momos").await[0].contains("\n1. "));
    assert!(h.say("s2", "find delhi ke momos").await[0].contains("\n1. "));
}

#[tokio::test]
async fn a_list_comes_with_cards_and_is_picked_from_by_number() {
    let h = harness_with(|p| set(p, "OPEN_LINKS", "true"), |e| e);
    let link = |i: usize| format!("https://www.instagram.com/reel/R{i}/");
    for i in 1..=3 {
        let text = format!("momos stall {i} {}", link(i));
        h.say(&format!("m{i}"), &text).await;
    }
    h.work().await;

    let said = h.say("a1", "/find food").await;
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(
        said[0].starts_with("3 saved in food, newest today\n\n1. "),
        "{said:?}"
    );
    assert!(!said[0].contains("Send more"), "{said:?}");
    assert!(!said[0].contains("http"), "{said:?}");

    let cards = h.messenger.cards.lock().unwrap().clone();
    let links: Vec<_> = cards.iter().map(|c| c.link.clone()).collect();
    assert_eq!(
        links,
        [link(3), link(2), link(1)],
        "in the order of the list"
    );
    assert!(cards[0].subtitle.starts_with("food, "), "{cards:?}");
    assert_eq!(
        cards[0].picture.as_deref(),
        Some("https://x.fbcdn.net/cover.jpg")
    );
    assert_eq!(cards[1].picture, None, "only from Instagram's own servers");

    // What it is, then the link alone, which Instagram turns into a preview.
    let said = h.say("a2", "2").await;
    assert_eq!(said.len(), 2, "{said:?}");
    assert!(said[0].contains("food, saved today, #2"), "{said:?}");
    assert_eq!(said[1], link(2));
    let said = h.say("a3", "9").await;
    assert_eq!(said, ["The last list has 3 reels."]);
    h.say("a4", "delete 3").await;
    assert_eq!(h.say("a5", "1").await, ["That one is deleted."]);

    // The list goes with everything else.
    h.say("a6", "forget me yes").await;
    assert_eq!(h.app.db.kv_get(&format!("list:{OWNER}")).unwrap(), None);
}

#[tokio::test]
async fn more_goes_on_where_the_last_list_ended() {
    let h = harness();
    let none = h.say("a0", "more").await;
    assert!(none[0].starts_with("There is no list"), "{none:?}");
    for i in 1..=12 {
        let caption = format!("momos stall {i}");
        h.deliver(OWNER, reel(&format!("m{i}"), &format!("{i}"), &caption))
            .await;
    }
    h.work().await;

    for (id, ask, headers) in [
        (
            "b",
            "food",
            [
                "12 saved in food, newest today",
                "6 to 10 of 12 saved in food",
                "11 to 12 of 12 saved in food",
            ],
        ),
        (
            "c",
            "/find momos",
            ["The 5 closest to momos", "More for momos", "More for momos"],
        ),
    ] {
        let mut listed = Vec::new();
        for (page, header) in headers.iter().enumerate() {
            let text = if page == 0 { ask } else { "Show more" };
            let said = h.say(&format!("{id}{page}"), text).await;
            assert!(said[0].starts_with(&format!("{header}\n\n")), "{said:?}");
            assert_eq!(said[0].contains("Send more"), page < 2, "{said:?}");
            let lines = said[0].lines().filter(|line| line.contains(". "));
            listed.extend(lines.map(str::to_string));
        }
        assert_eq!(listed.len(), 12, "{listed:?}");
        for (number, line) in (1..).zip(&listed) {
            assert!(line.starts_with(&format!("{number}. ")), "{listed:?}");
        }
        let names: HashSet<_> = listed.iter().filter_map(|l| l.split_once(". ")).collect();
        let names: HashSet<_> = names.into_iter().map(|(_, name)| name).collect();
        assert_eq!(names.len(), 12, "each once: {listed:?}");
        let said = h.say(&format!("{id}end"), "more").await;
        assert_eq!(said, ["That was all of them."]);
    }
}

#[tokio::test]
async fn only_find_searches_and_the_rest_is_greeted() {
    let h = harness();
    let said = h.say("a1", "momos").await;
    assert!(said[0].starts_with("Hi. Share a reel with me"), "{said:?}");
    h.deliver(OWNER, reel("m1", "1", "Paneer tikka stall"))
        .await;
    h.work().await;
    for (id, text) in [("a2", "ok thanks"), ("a3", "paneer"), ("a4", "hi")] {
        let said = h.say(id, text).await;
        assert!(
            said[0].starts_with("Hi. Share a new reel to save it"),
            "{said:?}"
        );
        // What it suggests works.
        let example = said[0].lines().last().unwrap();
        let found = h.say(&format!("{id}f"), example).await;
        assert!(found[0].starts_with("1 found for "), "{example}: {found:?}");
    }
}

/// The example in the README.
#[tokio::test]
async fn a_tech_project_is_found_by_category_and_by_words() {
    let h = harness();
    let caption = "How to build a mini random number generator with a Zener diode \
                   #electronics #projects";
    h.deliver(OWNER, reel("m1", "1", caption)).await;
    let said = h.work().await;
    assert!(said[0].contains("\nFind it in tech, #1"), "{said:?}");
    for (id, text) in [
        ("a1", "find tech"),
        ("a2", "find projects"),
        ("a3", "find zenner diode"),
    ] {
        let said = h.say(id, text).await;
        assert!(said[0].contains("\n1. "), "{text}: {said:?}");
    }
}
