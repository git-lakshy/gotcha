//! From a shared reel or a pasted link to a filed reel.

use super::*;

struct PanicsOnce {
    panicked: Mutex<bool>,
    inner: Arc<dyn Extractor>,
}

#[async_trait]
impl Extractor for PanicsOnce {
    async fn extract(&self, input: ExtractionInput<'_>) -> Result<Extraction, StageError> {
        let first = !std::mem::replace(&mut *self.panicked.lock().unwrap(), true);
        assert!(!first, "deliberate panic inside a job");
        self.inner.extract(input).await
    }
}

#[tokio::test]
async fn share_search_send_and_unsend() {
    let h = harness();

    let said = h
        .deliver(OWNER, reel("m1", "555", "Best chowmein in Delhi 🍜"))
        .await;
    assert!(said.is_empty(), "it answers when it is done: {said:?}");

    let said = h.work().await;
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("type find and"), "the first one: {said:?}");
    assert!(said[0].contains("\nFind it in "), "{said:?}");
    let stored = h.app.db.get_reel(1).unwrap().unwrap();
    assert_eq!(stored.status, ReelStatus::Ready);
    assert_eq!(stored.video_path.as_deref(), Some("media/1.mp4"));
    assert!(h.data("media/1.mp4").is_file());
    assert!(h.data("thumbs/1.jpg").is_file());

    // The same delivery again changes and says nothing.
    assert!(
        h.deliver(OWNER, reel("m1", "555", "Best chowmein in Delhi 🍜"))
            .await
            .is_empty()
    );
    assert_eq!(h.total(), 1);
    // The same reel shared in a new message is recognised.
    assert_eq!(
        h.deliver(OWNER, reel("m2", "555", "Best chowmein in Delhi 🍜"))
            .await,
        ["Already saved as #1."]
    );

    let found = h.say("m3", "find chowmein").await;
    assert_eq!(found.len(), 1, "it has no lasting link: {found:?}");
    assert!(found[0].contains("\n1. "), "{found:?}");
    assert!(!found[0].contains("fbsbx"), "temporary links are not shown");
    assert!(h.say("m4", "find zebra crossing").await[0].starts_with("Nothing saved matches"));

    assert!(h.say("m5", "send #1").await.is_empty());
    let (to, url) = h.messenger.videos.lock().unwrap().remove(0);
    assert_eq!(to, OWNER);
    let path = url.strip_prefix("https://bot.example").unwrap().to_string();
    let length = std::fs::metadata(h.data("media/1.mp4")).unwrap().len();

    let got = h.ask("GET", &path).await;
    assert_eq!(got.status, StatusCode::OK);
    assert_eq!(got.headers[header::CONTENT_TYPE], "video/mp4");
    assert_eq!(
        got.headers[header::CONTENT_LENGTH],
        length.to_string().as_str()
    );
    assert_eq!(got.headers["x-content-type-options"], "nosniff");
    assert_eq!(got.headers[header::CACHE_CONTROL], "no-store");
    assert_eq!(got.body.len() as u64, length);

    let head = h.ask("HEAD", &path).await;
    assert_eq!(head.status, StatusCode::OK);
    assert_eq!(
        head.headers[header::CONTENT_LENGTH],
        length.to_string().as_str()
    );
    assert!(head.body.is_empty());

    for bad in [
        path.replace("/media/1?", "/media/2?"),
        path.replace("sig=", "sig=00"),
        "/media/1?exp=1&sig=00".to_string(),
        "/media/1".to_string(),
    ] {
        assert_eq!(
            h.ask("GET", &bad).await.status,
            StatusCode::FORBIDDEN,
            "{bad}"
        );
    }

    // Shared in two messages: it stays until both are unsent.
    for mid in ["m1", "m2"] {
        assert!(h.app.db.get_reel(1).unwrap().is_some());
        assert!(
            h.deliver(OWNER, json!({ "mid": mid, "is_deleted": true }))
                .await
                .is_empty()
        );
    }
    assert!(h.app.db.get_reel(1).unwrap().is_none());
    assert!(!h.data("media/1.mp4").exists());
    assert!(!h.data("thumbs/1.jpg").exists());
    assert_eq!(h.ask("GET", &path).await.status, StatusCode::NOT_FOUND);
    // A late redelivery of the unsent message does not bring it back.
    assert!(
        h.deliver(OWNER, reel("m1", "555", "Best chowmein in Delhi 🍜"))
            .await
            .is_empty()
    );
    assert_eq!(h.total(), 0);
}

#[tokio::test]
async fn pasted_links_are_saved_but_never_fetched() {
    let h = harness();
    let said = h
        .say(
            "m1",
            "paneer tikka stall https://www.instagram.com/reel/AbC123/?igsh=zzz",
        )
        .await;
    assert!(said.is_empty(), "{said:?}");
    assert!(h.work().await[0].contains("\nFind it in food"));
    assert!(h.fetcher.urls.lock().unwrap().is_empty());
    let stored = h.app.db.get_reel(1).unwrap().unwrap();
    assert_eq!(
        stored.source_url.as_deref(),
        Some("https://www.instagram.com/reel/AbC123/")
    );
    assert_eq!(stored.note, "paneer tikka stall");
    assert_eq!(stored.status, ReelStatus::Ready);
    assert_eq!(
        h.say("m2", "send 1").await,
        ["https://www.instagram.com/reel/AbC123/"]
    );

    assert!(h.say("m3", "instagram.com/p/NoWords").await.is_empty());
    let said = h.work().await;
    assert!(
        said[0].starts_with("Saved #2, but only its link"),
        "{said:?}"
    );
    assert_eq!(
        h.app.db.get_reel(2).unwrap().unwrap().status,
        ReelStatus::Ready
    );
}

#[tokio::test]
async fn a_temporary_download_failure_is_retried_later() {
    let h = harness();
    h.fetcher
        .failures
        .lock()
        .unwrap()
        .push_back(StageError::transient(std::io::Error::other("timeout")));
    h.deliver(OWNER, reel("m1", "1", "momos")).await;
    assert!(h.work().await.is_empty(), "nothing to report yet");
    assert_eq!(
        h.app.db.get_reel(1).unwrap().unwrap().status,
        ReelStatus::Pending
    );
    assert_eq!(
        h.fetcher.urls.lock().unwrap().len(),
        1,
        "not before its delay"
    );
}

#[tokio::test]
async fn an_unreadable_video_is_filed_from_its_caption() {
    let h = harness();
    let gone = || StageError::permanent(std::io::Error::other("403"));
    h.fetcher.failures.lock().unwrap().extend([gone(), gone()]);

    h.deliver(OWNER, reel("m1", "1", "gulab jamun recipe"))
        .await;
    let said = h.work().await;
    assert!(said[0].contains("from its words only"), "{said:?}");
    assert_eq!(
        h.app.db.get_reel(1).unwrap().unwrap().status,
        ReelStatus::Ready
    );
    assert!(h.say("s1", "find jamun").await[0].contains("\n1. "));

    // With no words at all there is nothing to file.
    h.deliver(OWNER, reel("m2", "2", "")).await;
    let said = h.work().await;
    assert!(
        said[0].starts_with("Unable to save the reel you sent."),
        "{said:?}"
    );
    assert_eq!(
        h.app.db.get_reel(2).unwrap().unwrap().status,
        ReelStatus::Failed
    );
}

#[tokio::test]
async fn reprocessing_without_the_media_keeps_the_old_result() {
    let h = harness_with(|pairs| pairs.push(("KEEP_VIDEOS", "false".into())), |e| e);
    h.deliver(OWNER, reel("m1", "1", "momos")).await;
    h.work().await;
    let before = h.app.db.get_reel(1).unwrap().unwrap();
    assert_eq!(before.video_path, None);
    assert!(!h.data("media/1.mp4").exists());
    assert!(before.thumbnail_path.is_some());

    h.fetcher
        .failures
        .lock()
        .unwrap()
        .push_back(StageError::permanent(std::io::Error::other("expired")));
    assert!(h.app.db.requeue(1).unwrap());
    assert!(h.work().await.is_empty());
    let after = h.app.db.get_reel(1).unwrap().unwrap();
    assert_eq!(after.status, ReelStatus::Ready);
    assert_eq!(after.summary, before.summary);
}

#[tokio::test]
async fn a_panic_or_a_failed_reply_does_not_stop_the_worker() {
    let h = harness_with(
        |_| {},
        |inner| {
            Arc::new(PanicsOnce {
                panicked: Mutex::new(false),
                inner,
            })
        },
    );
    h.deliver(OWNER, reel("m1", "1", "first")).await;
    h.deliver(OWNER, reel("m2", "2", "second")).await;
    *h.messenger.failing.lock().unwrap() = true;
    while worker::run_one(&h.app, 0).await.unwrap() {}
    let statuses: Vec<ReelStatus> = [1, 2]
        .map(|id| h.app.db.get_reel(id).unwrap().unwrap().status)
        .to_vec();
    // One job hit the panic and waits for its retry; the other is done.
    assert!(statuses.contains(&ReelStatus::Pending), "{statuses:?}");
    assert!(statuses.contains(&ReelStatus::Ready), "{statuses:?}");
}

#[tokio::test]
async fn sharing_a_failed_reel_again_retries_it() {
    let h = harness();
    h.fetcher
        .failures
        .lock()
        .unwrap()
        .push_back(StageError::permanent(std::io::Error::other("403")));
    h.deliver(OWNER, reel("m1", "7", "")).await;
    h.work().await;
    assert_eq!(
        h.app.db.get_reel(1).unwrap().unwrap().status,
        ReelStatus::Failed
    );

    assert!(h.deliver(OWNER, reel("m2", "7", "")).await.is_empty());
    let said = h.work().await;
    assert!(said[0].contains("what #1 is about"), "{said:?}");
    assert_eq!(
        h.app.db.get_reel(1).unwrap().unwrap().status,
        ReelStatus::Ready
    );
    assert_eq!(
        h.deliver(OWNER, reel("m3", "7", "")).await,
        ["Already saved as #1."]
    );
}

#[tokio::test]
async fn an_unsend_that_arrives_first_wins() {
    let h = harness();
    assert!(
        h.deliver(OWNER, json!({ "mid": "m1", "is_deleted": true }))
            .await
            .is_empty()
    );
    assert!(h.deliver(OWNER, reel("m1", "1", "momos")).await.is_empty());
    assert_eq!(h.total(), 0);
}

#[tokio::test]
async fn a_video_instagram_cannot_take_is_converted_before_sending() {
    let h = harness();
    h.deliver(OWNER, reel("m1", "1", "momos")).await;
    h.work().await;
    // Stand in for a container Instagram does not accept.
    ffmpeg(
        &["-i", h.data("media/1.mp4").to_str().unwrap(), "-c", "copy"],
        &h.data("media/1.mkv"),
    );
    std::fs::remove_file(h.data("media/1.mp4")).unwrap();
    assert!(
        h.app
            .db
            .set_media(1, Some("media/1.mkv"), Some("thumbs/1.jpg"))
            .unwrap()
    );

    let said = h.say("m2", "send 1").await;
    assert!(
        said[0].starts_with("Shrinking the video for #1"),
        "{said:?}"
    );
    let (_, url) = h.messenger.videos.lock().unwrap().remove(0);
    let path = url.strip_prefix("https://bot.example").unwrap();
    let got = h.ask("GET", path).await;
    assert_eq!(got.status, StatusCode::OK);
    assert_eq!(got.headers[header::CONTENT_TYPE], "video/mp4");
    assert_eq!(got.body, std::fs::read(h.data("send/1.mp4")).unwrap());

    assert_eq!(h.say("m3", "delete 1").await, ["Deleted #1."]);
    assert!(!h.data("send/1.mp4").exists());
    assert!(!h.data("media/1.mkv").exists());
}

/// Hears the same words in every video, or fails for good.
struct Hears(Option<&'static str>);

#[async_trait]
impl Transcriber for Hears {
    async fn transcribe(&self, speech: &[u8]) -> Result<String, StageError> {
        assert!(speech.starts_with(b"OggS"));
        match self.0 {
            Some(words) => Ok(words.into()),
            None => Err(StageError::permanent(std::io::Error::other("bad model"))),
        }
    }
}

#[tokio::test]
async fn speech_is_searchable_and_its_loss_is_not_fatal() {
    let h = build_harness(
        |_| {},
        |e| e,
        Arc::new(Hears(Some("add a pinch of saffron"))),
    );
    h.deliver(OWNER, reel("m1", "1", "dessert")).await;
    h.work().await;
    assert!(h.say("s1", "find saffron").await[0].contains("\n1. "));

    let h = build_harness(|_| {}, |e| e, Arc::new(Hears(None)));
    h.deliver(OWNER, reel("m1", "1", "dessert")).await;
    assert!(h.work().await[0].contains("\nFind it in "));
    assert_eq!(
        h.app.db.get_reel(1).unwrap().unwrap().status,
        ReelStatus::Ready
    );
}

#[tokio::test]
async fn files_written_just_before_a_crash_go_with_the_reel() {
    let h = harness();
    h.deliver(OWNER, reel("m1", "1", "momos")).await;
    // Written, but the process died before recording them.
    std::fs::write(h.data("media/1.mp4"), "video").unwrap();
    std::fs::write(h.data("thumbs/1.jpg"), "frame").unwrap();
    h.unsend("m1").await;
    assert!(!h.data("media/1.mp4").exists());
    assert!(!h.data("thumbs/1.jpg").exists());
}

#[tokio::test]
async fn words_sent_with_a_saved_link_are_added() {
    let h = harness();
    let link = "https://www.instagram.com/reel/abc/";
    h.say("m1", link).await;
    h.work().await;
    let said = h
        .say("m2", &format!("best momos majnu ka tila {link}"))
        .await;
    assert_eq!(said, ["Added your note to #1."]);
    assert!(h.work().await.is_empty());
    assert_eq!(h.get(1).note, "best momos majnu ka tila");
    assert_eq!(h.get(1).status, ReelStatus::Ready);
    assert_eq!(h.get(1).category, Category::Food, "processed again");
    assert!(h.say("s1", "find momos").await[0].contains("\n1. "));

    let said = h
        .say("m3", &format!("Best  MOMOS majnu ka tila {link}"))
        .await;
    assert!(said[0].starts_with("Already saved as #1."), "{said:?}");
    assert_eq!(h.get(1).note, "best momos majnu ka tila");

    h.say("m4", &format!("go on a sunday {link}")).await;
    assert_eq!(h.get(1).note, "best momos majnu ka tila\ngo on a sunday");

    for i in 0..10 {
        h.say(
            &format!("n{i}"),
            &format!("{} {i} {link}", "long ".repeat(200)),
        )
        .await;
    }
    assert!(h.get(1).note.len() <= 4000);
}

#[tokio::test]
async fn words_sent_with_a_reshared_reel_are_added() {
    let h = harness();
    h.deliver(OWNER, reel("m1", "5", "")).await;
    h.work().await;
    let mut again = reel("m2", "5", "weekend thali");
    again["text"] = json!("sharma ji ka dhaba jaipur");
    assert_eq!(h.deliver(OWNER, again).await, ["Added your note to #1."]);
    h.work().await;
    let stored = h.get(1);
    assert_eq!(stored.note, "sharma ji ka dhaba jaipur");
    assert_eq!(stored.caption, "weekend thali");
    assert!(h.say("s1", "find dhaba").await[0].contains("\n1. "));
}

#[tokio::test]
async fn a_pasted_link_revives_a_failed_reel() {
    let h = harness();
    let link = "https://www.instagram.com/reel/Zz9/";
    h.say("m1", link).await;
    let job = h
        .app
        .db
        .claim_job(now(), 60, &HashSet::new())
        .unwrap()
        .unwrap();
    h.app.db.fail_job(job.id, "boom", None).unwrap();
    assert_eq!(h.get(1).status, ReelStatus::Failed);

    assert!(h.say("m2", link).await.is_empty());
    h.work().await;
    assert_eq!(h.get(1).status, ReelStatus::Ready);
}

#[tokio::test]
async fn the_filed_reply_survives_a_crash_after_saving() {
    let h = harness();
    h.deliver(OWNER, reel("m1", "555", "Best chowmein in Delhi"))
        .await;
    // The process dies between saving the result and completing the job.
    h.app
        .db
        .claim_job(now(), 4200, &HashSet::new())
        .unwrap()
        .unwrap();
    let extraction = Extraction {
        category: Category::Food,
        title: String::new(),
        summary: "Best chowmein".into(),
        tags: vec![],
        keywords: vec![],
        places: vec![],
    };
    h.app.db.save_extraction(1, "", &extraction).unwrap();
    h.app.db.release_jobs().unwrap();
    let said = h.work().await;
    assert_eq!(said.len(), 1, "{said:?}");
    assert!(said[0].contains("\nFind it in "), "{said:?}");
    // Once only.
    h.app.db.requeue(1).unwrap();
    assert!(h.work().await.is_empty());
}

#[tokio::test]
async fn a_revived_reel_downloads_its_media_again() {
    let h = harness();
    let bad = h.dir.path().join("bad.bin");
    std::fs::write(&bad, b"\0\0\0\x18ftypisomgarbagegarbage").unwrap();
    *h.fetcher.picture.lock().unwrap() = Some(bad);
    h.deliver(OWNER, reel("m1", "77", "")).await;
    h.work().await;
    assert_eq!(h.get(1).status, ReelStatus::Failed);

    *h.fetcher.picture.lock().unwrap() = None;
    assert!(h.deliver(OWNER, reel("m2", "77", "")).await.is_empty());
    let said = h.work().await;
    assert!(said[0].contains("what #1 is about"), "{said:?}");
    assert_eq!(h.fetcher.urls.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn lines_in_a_note_are_kept() {
    let h = harness();
    h.say(
        "m1",
        "https://www.instagram.com/reel/q/\n\u{1F4CD} Cafe Blue, Delhi\ngreat coffee, loved it",
    )
    .await;
    h.work().await;
    let stored = h.get(1);
    assert_eq!(
        stored.note,
        "\u{1F4CD} Cafe Blue, Delhi\ngreat coffee, loved it"
    );
    assert_eq!(stored.places.len(), 1, "{:?}", stored.places);
    assert_eq!(stored.places[0].name, "Cafe Blue");
    assert_eq!(stored.places[0].city.as_deref(), Some("Delhi"));
}

#[tokio::test]
async fn media_on_an_unlisted_host_is_reported() {
    let h = harness();
    let message = |mid: &str, id: &str, title: &str| {
        json!({ "mid": mid, "attachments": [{ "type": "ig_reel", "payload": {
            "reel_video_id": id, "title": title,
            "url": "https://video.newcdn.example/x.mp4?id=".to_string() + id,
        }}]})
    };
    h.deliver(OWNER, message("m1", "9", "nice momos")).await;
    let said = h.work().await;
    assert!(said[0].contains("couldn't watch the video"), "{said:?}");
    assert!(h.fetcher.urls.lock().unwrap().is_empty());

    h.deliver(OWNER, message("m2", "10", "")).await;
    let said = h.work().await;
    assert!(
        said[0].starts_with("Unable to save the reel you sent."),
        "{said:?}"
    );
}

#[tokio::test]
async fn unsending_one_of_two_shares_keeps_the_reel() {
    let h = harness();
    let mut first = reel("m1", "5", "momos");
    first["text"] = json!("zebraword from the first");
    h.deliver(OWNER, first).await;
    h.work().await;
    let mut second = reel("m2", "5", "momos");
    second["text"] = json!("giraffeword from the second");
    h.deliver(OWNER, second).await;
    h.work().await;

    h.unsend("m1").await;
    assert_eq!(h.total(), 1);
    // The unsent words go, the reel is processed again and stays quiet.
    assert!(h.work().await.is_empty());
    let stored = h.get(1);
    assert_eq!(stored.note, "giraffeword from the second");
    assert_eq!(stored.status, ReelStatus::Ready);
    assert!(!format!("{stored:?}").contains("zebraword"));
    assert_eq!(h.stored("zebraword"), 0);
    assert!(h.say("s1", "find zebraword").await[0].starts_with("Nothing saved matches"));

    h.unsend("m2").await;
    assert_eq!(h.total(), 0);
    assert!(!h.data("media/1.mp4").exists());
}

#[tokio::test]
async fn a_requeued_reel_is_not_reported_as_failed() {
    let h = harness();
    h.deliver(OWNER, reel("m1", "1", "")).await;
    h.fail_next_download();
    let db = h.app.db.clone();
    *h.fetcher.during.lock().unwrap() = Some(Box::new(move || {
        db.requeue(1).unwrap();
    }));
    assert!(worker::run_one(&h.app, 0).await.unwrap());
    let said = h.messenger.take();
    assert!(said.is_empty(), "{said:?}");
    // The new job still runs and reports.
    let said = h.work().await;
    assert!(said[0].contains("what #1 is about"), "{said:?}");
}

/// Unsent words must not come back through a job that was already running.
#[tokio::test]
async fn a_running_job_does_not_write_back_unsent_words() {
    let h = harness();
    let mut first = reel("m1", "5", "");
    first["text"] = json!("zebraword");
    h.deliver(OWNER, first).await;
    h.deliver(OWNER, reel("m2", "5", "")).await;
    let app = h.app.clone();
    *h.fetcher.during.lock().unwrap() = Some(Box::new(move || {
        app.db.delete_by_message(OWNER, "m1").unwrap();
    }));
    assert!(worker::run_one(&h.app, 0).await.unwrap());
    assert!(!format!("{:?}", h.get(1)).contains("zebraword"));
    let said = h.work().await;
    assert!(said[0].contains("what #1 is about"), "{said:?}");
    assert!(!format!("{:?}", h.get(1)).contains("zebraword"));
}

#[tokio::test]
async fn a_pasted_link_is_opened_and_its_video_watched() {
    let (h, eyes) = looking(Category::Travel);
    h.opener.answers.lock().unwrap().push_back(Ok(Opened {
        media_url: Some("https://x.fbcdn.net/v.mp4?sig=1".into()),
        caption: "Unique places around Gokarna".into(),
        ..Opened::default()
    }));
    let link = "https://www.instagram.com/reel/AbC123/";
    assert!(h.say("m1", link).await.is_empty());
    let said = h.work().await;
    assert!(said[0].contains("\nFind it in travel"), "{said:?}");
    assert!(!said[0].contains("from its words only"), "{said:?}");
    assert_eq!(*h.opener.links.lock().unwrap(), [link]);
    let seen = eyes.seen.lock().unwrap().clone();
    assert!(seen[0].0 > 1, "several frames were looked at: {seen:?}");
    assert_eq!(seen[0].1, "Unique places around Gokarna");

    let stored = h.get(1);
    assert_eq!(stored.caption, "Unique places around Gokarna");
    assert!(stored.thumbnail_path.is_some());
    // The link gives the reel back, so the video need not stay.
    assert_eq!(stored.video_path, None);
    assert!(!h.data("media/1.mp4").exists());
    assert_eq!(h.say("m2", "send 1").await, [link]);
    assert!(h.say("m3", "find gokarna").await[0].contains("\n1. "));

    // Deleted since: what was seen in the video is not forgotten.
    h.say("m4", &format!("go in october {link}")).await;
    h.work().await;
    let after = h.get(1);
    assert_eq!(after.status, ReelStatus::Ready);
    assert_eq!(after.tags, ["waterfall"]);
    assert_eq!(after.note, "go in october");
}

#[tokio::test]
async fn a_link_that_leads_off_the_media_hosts_is_not_followed() {
    let (h, _) = looking(Category::Travel);
    h.opener.answers.lock().unwrap().push_back(Ok(Opened {
        media_url: Some("https://192.168.0.1/admin".into()),
        ..Opened::default()
    }));
    h.say("m1", "https://www.instagram.com/reel/AbC123/").await;
    h.work().await;
    assert!(h.fetcher.urls.lock().unwrap().is_empty());
    assert_eq!(h.get(1).status, ReelStatus::Failed);
}

#[tokio::test]
async fn what_cannot_be_placed_is_missed_until_it_is_moved() {
    // The post is gone and came without words.
    let (h, _) = looking(Category::Missed);
    h.say("m1", "https://www.instagram.com/reel/Gone1/").await;
    let said = h.work().await;
    assert!(
        said[0].starts_with("Unable to save this reel:\nhttps://www.instagram.com/reel/Gone1/\n"),
        "{said:?}"
    );
    assert_eq!(h.get(1).category, Category::Missed);
    // Watched, but it says nothing.
    h.deliver(OWNER, reel("m2", "2", "")).await;
    let said = h.work().await;
    assert!(said[0].contains("recat 2"), "{said:?}");
    assert_eq!(h.get(2).status, ReelStatus::Ready);

    let list = h.say("a1", "missed this").await;
    assert!(
        list[0].starts_with("2 saved that I couldn't place") && list[0].contains("\n2. "),
        "{list:?}"
    );
    assert_eq!(h.say("a2", "recat 2 food").await, ["#2 is now food."]);
    assert!(!h.say("a3", "missed").await[0].contains("\n2. "));
}

#[tokio::test]
async fn only_the_end_of_a_failure_is_reported() {
    let h = harness();
    let timeout = || StageError::transient(std::io::Error::other("timeout"));
    let bad = h.dir.path().join("bad.bin");
    std::fs::write(&bad, b"\0\0\0\x18ftypisomgarbagegarbage").unwrap();
    *h.fetcher.picture.lock().unwrap() = Some(bad);
    h.deliver(OWNER, reel("m1", "1", "")).await;
    let mut said = Vec::new();
    for attempt in 1..=worker::MAX_ATTEMPTS {
        if attempt < worker::MAX_ATTEMPTS {
            h.fetcher.failures.lock().unwrap().push_back(timeout());
        }
        // As if its delay had passed.
        let later = now() + 100_000;
        let job = h.app.db.claim_job(later, 60, &HashSet::new()).unwrap();
        worker::run_job(&h.app, job.unwrap(), 0).await.unwrap();
        said.push(h.messenger.take());
    }
    let counts: Vec<_> = said.iter().map(Vec::len).collect();
    assert_eq!(counts, [0, 0, 0, 0, 1], "{said:?}");
    assert!(said[4][0].starts_with("Unable to save"), "{said:?}");
}

#[tokio::test]
async fn every_picture_of_a_pasted_post_is_looked_at() {
    let (h, eyes) = looking(Category::Travel);
    let picture = h.dir.path().join("one.jpg");
    ffmpeg(
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=640x640",
            "-frames:v",
            "1",
        ],
        &picture,
    );
    *h.fetcher.picture.lock().unwrap() = Some(picture);
    let at = |i: usize| format!("https://x.fbcdn.net/{i}.jpg");
    h.opener.answers.lock().unwrap().push_back(Ok(Opened {
        media_url: Some(at(1)),
        others: vec![at(2), "https://evil.example/3.jpg".into(), at(4)],
        caption: "Three places".into(),
    }));
    h.say("m1", "https://www.instagram.com/p/AbC123/").await;
    let said = h.work().await;
    assert!(said[0].contains("\nFind it in travel"), "{said:?}");
    assert_eq!(*h.fetcher.urls.lock().unwrap(), [at(1), at(2), at(4)]);
    assert_eq!(eyes.seen.lock().unwrap()[0].0, 3);
    assert!(!h.data("media/1.part").exists());
}

#[tokio::test]
async fn shared_posts_are_ignored() {
    let h = harness();
    for (id, kind) in [("p1", "ig_post"), ("p2", "post"), ("p3", "share")] {
        let post = json!({ "mid": id, "attachments": [{ "type": kind, "payload": {
            "title": "linen shirts sale",
            "url": "https://lookaside.fbsbx.com/ig_messaging_cdn/?asset_id=9",
        }}]});
        assert!(h.deliver(OWNER, post).await.is_empty(), "{kind}");
    }
    assert_eq!(h.total(), 0);
}
