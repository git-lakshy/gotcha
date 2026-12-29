//! Who is let in, what they can see, and what is kept of them.

use super::*;

#[tokio::test]
async fn strangers_get_nothing() {
    let h = harness();
    assert!(h.deliver("222", reel("s1", "1", "spam")).await.is_empty());
    assert!(
        h.deliver("222", json!({ "mid": "s2", "text": "recent" }))
            .await
            .is_empty()
    );
    assert!(
        h.deliver(ACCOUNT, json!({ "mid": "s3", "text": "help" }))
            .await
            .is_empty()
    );
    assert_eq!(h.total(), 0);
    assert!(h.work().await.is_empty());
}

#[tokio::test]
async fn only_reels_are_stored_not_what_people_type() {
    let h = harness();
    h.say("t1", "find MYPRIVATETEXT").await;
    h.deliver("666", reel("s1", "1", "STRANGERSECRET")).await;
    let body = "UNREADABLE {".to_string();
    let signature = sign(&body);
    assert_eq!(h.post(body, Some(signature)).await, StatusCode::OK);
    for text in ["MYPRIVATETEXT", "STRANGERSECRET", "UNREADABLE"] {
        assert_eq!(h.stored(text), 0, "{text}");
    }
}

#[tokio::test]
async fn delete_purges_every_message_that_referred_to_the_reel() {
    let h = harness();
    h.fail_next_download();
    h.deliver(OWNER, reel("m1", "v1", "")).await;
    h.work().await;
    // A revival, then a plain duplicate.
    h.deliver(OWNER, reel("m2", "v1", "SECONDCAPTION")).await;
    h.work().await;
    h.deliver(OWNER, reel("m3", "v1", "THIRDCAPTION")).await;
    assert!(h.stored("SECONDCAPTION") > 0);

    h.say("c1", "delete 1").await;
    assert_eq!(h.stored("SECONDCAPTION") + h.stored("THIRDCAPTION"), 0);
    // Meta delivering one of them again must not put the content back.
    h.deliver(OWNER, reel("m2", "v1", "SECONDCAPTION")).await;
    assert_eq!(h.stored("SECONDCAPTION"), 0);
}

#[tokio::test]
async fn a_redelivery_of_an_unsent_message_is_not_stored() {
    let h = harness();
    h.deliver(OWNER, reel("m1", "v1", "REDELIVERED")).await;
    h.unsend("m1").await;
    assert_eq!(h.stored("REDELIVERED"), 0);
    assert!(
        h.deliver(OWNER, reel("m1", "v1", "REDELIVERED"))
            .await
            .is_empty()
    );
    assert_eq!(h.stored("REDELIVERED"), 0);
    // Nor when the unsend arrived first.
    h.unsend("m9").await;
    h.deliver(OWNER, reel("m9", "v9", "NEVERSEEN")).await;
    assert_eq!(h.stored("NEVERSEEN"), 0);
}

#[tokio::test]
async fn nothing_of_a_deleted_reel_is_left_in_the_database_files() {
    let h = harness();
    h.deliver(OWNER, reel("m1", "1", "ZZCAPTIONWORD")).await;
    let extraction = Extraction {
        category: Category::Food,
        title: String::new(),
        summary: "ZZSUMMARYWORD".into(),
        tags: vec!["zztagword".into()],
        keywords: vec![],
        places: vec![ExtractedPlace {
            name: "Zzsecretcafe".into(),
            city: None,
            country: None,
        }],
    };
    h.app
        .db
        .save_extraction(1, "ZZSPOKENWORD", &extraction)
        .unwrap();
    h.unsend("m1").await;
    for file in ["reel-watcher.db", "reel-watcher.db-wal"] {
        let bytes = std::fs::read(h.data(file)).unwrap_or_default();
        let text = String::from_utf8_lossy(&bytes).to_lowercase();
        for word in ["zzcaption", "zzsummary", "zztag", "zzspoken", "zzsecret"] {
            assert!(!text.contains(word), "{word} left in {file}");
        }
    }
}

#[tokio::test]
async fn each_sender_has_a_library_of_their_own() {
    const OTHER: &str = "222";
    let h = harness_with(
        |pairs| {
            pairs.retain(|(name, _)| *name != "ALLOWED_SENDER_IDS");
            pairs.push(("ALLOWED_SENDER_IDS", format!("{OWNER},{OTHER}")));
        },
        |e| e,
    );
    let caption = "momos 📍 Indiranagar, Bengaluru";
    h.deliver(OWNER, reel("m1", "1", caption)).await;
    // The very same reel: it is new to this person, not a duplicate.
    let said = h.deliver(OTHER, reel("o1", "1", caption)).await;
    assert!(said.is_empty(), "{said:?}");
    h.work().await;

    let ask = async |mid: &str, text: &str| {
        h.deliver(OTHER, json!({ "mid": mid, "text": text }))
            .await
            .join("\n")
    };
    for (mid, text) in [
        ("a1", "recent"),
        ("a2", "momos"),
        ("a3", "food"),
        ("a4", "places"),
        ("a5", "places bengaluru"),
        // Misspelt, so the second, corrected search runs too.
        ("a6", "momso"),
    ] {
        let said = ask(mid, text).await;
        assert!(
            !said.contains("#1") && !said.contains("\n2. "),
            "{text}: {said}"
        );
        let listed = h.app.db.kv_get(&format!("list:{OTHER}")).unwrap();
        assert!(listed.unwrap().ends_with("\"ids\":[2]}"), "{text}: {said}");
    }
    assert!(ask("b1", "stats").await.starts_with("1 "));
    for (mid, text) in [("c1", "info 1"), ("c2", "send 1"), ("c3", "delete 1")] {
        assert_eq!(ask(mid, text).await, "No reel #1.", "{text}");
    }
    assert_eq!(ask("c4", "recat 1 travel").await, "No reel #1.");

    // Taking back one's own message leaves the other library alone.
    h.deliver(OTHER, json!({ "mid": "o1", "is_deleted": true }))
        .await;
    assert_eq!(h.total(), 1);
    assert_eq!(h.get(1).category.as_str(), "food");
}

#[tokio::test]
async fn people_take_turns() {
    let h = harness_with(|p| set(p, "MAX_PEOPLE", "2"), |e| e);
    for i in 1..=3 {
        h.deliver("a", reel(&format!("a{i}"), &format!("{i}"), "momos"))
            .await;
    }
    h.deliver("b", reel("b1", "9", "dosa")).await;
    let mut order = Vec::new();
    while let Some(job) = h.app.db.claim_job(now(), 60, &HashSet::new()).unwrap() {
        order.push(job.reel_id);
        h.app.db.complete_job(job.id).unwrap();
    }
    assert_eq!(order, [1, 4, 2, 3]);
}

#[tokio::test]
async fn whoever_writes_first_is_let_in_and_nobody_else() {
    let h = on_zernio();
    let say = async |message: Value| {
        let answer = h.request(zernio_request(message, ZERNIO_KEY)).await;
        assert_eq!(answer.status, StatusCode::OK);
        h.app.flush_deliveries().await;
        h.messenger.take()
    };
    let said = say(from("777", "a1", Some("hi there"), None)).await;
    assert!(said[0].starts_with("Hi. Share a reel with me"), "{said:?}");
    let said = say(from("777", "a2", None, Some("best momos in delhi"))).await;
    assert!(said.is_empty(), "{said:?}");
    let filed = h.work().await;
    assert!(filed[0].contains("\nFind it in food"), "{filed:?}");
    for (id, words) in [
        ("a3", "Find momos"),
        ("a4", "/find momos"),
        ("a5", "search momos"),
    ] {
        let said = say(from("777", id, Some(words), None)).await;
        assert!(said[0].contains("\n1. "), "{words}: {said:?}");
    }
    assert_eq!(say(from("777", "a6", Some("hi"), None)).await.len(), 1);

    // One place, and it is taken.
    let said = say(from("888", "b1", None, Some("goa beach"))).await;
    assert!(said.is_empty(), "{said:?}");
    assert!(
        say(from("888", "b2", Some("hello?"), None))
            .await
            .is_empty()
    );
    assert_eq!(
        (h.total(), h.stored("888")),
        (1, 0),
        "nothing of theirs is kept"
    );
    say(from("777", "a7", Some("forget me yes"), None)).await;
    let said = say(from("888", "b3", None, Some("goa beach"))).await;
    assert!(said.is_empty(), "{said:?}");
    assert!(h.work().await[0].contains("type find and"));
}

#[tokio::test]
async fn a_list_shuts_out_whoever_got_in_first() {
    let h = harness();
    h.app.db.join("222", now(), 1).unwrap();
    let hello = json!({ "mid": "s1", "text": "hi" });
    assert!(h.deliver("222", hello).await.is_empty());
    // With places left beside the list, they are in.
    let h = harness_with(|p| set(p, "MAX_PEOPLE", "1"), |e| e);
    let gone = json!({ "mid": "s0", "is_deleted": true });
    h.deliver("222", gone).await;
    assert!(!h.app.is_in("222").unwrap(), "unsending lets nobody in");
    let hello = |mid: &str| json!({ "mid": mid, "text": "hi" });
    assert_eq!(h.deliver("222", hello("s1")).await.len(), 1);
    assert!(h.deliver("333", hello("s2")).await.is_empty());
    assert_eq!(h.say("s3", "hi").await.len(), 1, "listed, so always in");
}
