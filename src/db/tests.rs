use std::collections::HashSet;

use super::{
    places::MAX_PLACES,
    reels::{MAX_TAGS, MAX_TEXT, MAX_TRANSCRIPT},
    *,
};
use crate::{
    search::SearchQuery,
    types::{Category, ExtractedPlace, Extraction, NewReel, Reel, ReelStatus},
};

fn db() -> Db {
    Db::open_in_memory().unwrap()
}

fn new_reel(message: &str) -> NewReel {
    NewReel {
        sender_id: "owner".into(),
        message_id: message.into(),
        ..NewReel::default()
    }
}

fn insert(db: &Db, reel: &NewReel) -> i64 {
    match db.insert_reel(reel).unwrap() {
        InsertOutcome::Inserted(id) => id,
        other => panic!("not inserted: {other:?}"),
    }
}

fn add(db: &Db, message: &str) -> i64 {
    insert(db, &new_reel(message))
}

fn place(name: &str, city: Option<&str>) -> ExtractedPlace {
    ExtractedPlace {
        name: name.into(),
        city: city.map(Into::into),
        country: None,
    }
}

fn extraction(category: Category, summary: &str) -> Extraction {
    Extraction {
        category,
        title: String::new(),
        summary: summary.into(),
        tags: Vec::new(),
        keywords: Vec::new(),
        places: Vec::new(),
    }
}

fn count(db: &Db, table: &str) -> i64 {
    db.lock()
        .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

fn ids(reels: Vec<Reel>) -> Vec<i64> {
    reels.into_iter().map(|r| r.id).collect()
}

fn found(db: &Db, text: &str) -> Vec<i64> {
    ids(db
        .search(
            &SearchQuery {
                text,
                category: None,
            },
            20,
        )
        .unwrap())
}

#[test]
fn db_is_shareable() {
    fn check<T: Clone + Send + Sync + 'static>() {}
    check::<Db>();
}

#[test]
fn insert_stores_reel_and_one_job() {
    let db = db();
    let id = insert(
        &db,
        &NewReel {
            caption: "cap".into(),
            note: "note".into(),
            reel_video_id: Some("v1".into()),
            source_url: Some("https://example.com/r/1".into()),
            attachment_index: 2,
            ..new_reel("m1")
        },
    );
    let reel = db.get_reel(id).unwrap().unwrap();
    assert_eq!((reel.caption.as_str(), reel.note.as_str()), ("cap", "note"));
    assert_eq!(reel.status, ReelStatus::Pending);
    assert_eq!(reel.category, Category::Other);
    assert!(!reel.category_locked && reel.tags.is_empty() && reel.places.is_empty());
    assert!(reel.created_at > 0);
    assert_eq!(count(&db, "jobs"), 1);
    assert_eq!(count(&db, "reels_fts"), 1);
    assert!(db.get_reel(id + 1).unwrap().is_none());
}

#[test]
fn duplicates_by_message_video_id_and_url() {
    let db = db();
    let first = insert(
        &db,
        &NewReel {
            reel_video_id: Some("v1".into()),
            caption: "original".into(),
            ..new_reel("m1")
        },
    );
    let second = insert(
        &db,
        &NewReel {
            source_url: Some("https://x.test/a".into()),
            ..new_reel("m2")
        },
    );
    let dup = |r: NewReel| db.insert_reel(&r).unwrap();

    assert_eq!(dup(new_reel("m1")), InsertOutcome::Duplicate(first));
    let same_video = NewReel {
        reel_video_id: Some(" v1 ".into()),
        caption: "changed".into(),
        ..new_reel("m3")
    };
    assert_eq!(dup(same_video), InsertOutcome::Duplicate(first));
    let same_url = NewReel {
        source_url: Some("https://x.test/a".into()),
        ..new_reel("m4")
    };
    assert_eq!(dup(same_url), InsertOutcome::Duplicate(second));
    // Priority: message, then video id, then url, whatever the ids are.
    let conflicting = NewReel {
        reel_video_id: Some("v1".into()),
        ..new_reel("m2")
    };
    assert_eq!(dup(conflicting), InsertOutcome::Duplicate(second));
    let video_and_url = NewReel {
        reel_video_id: Some("v1".into()),
        source_url: Some("https://x.test/a".into()),
        ..new_reel("m5")
    };
    assert_eq!(dup(video_and_url), InsertOutcome::Duplicate(first));
    assert_eq!(db.get_reel(first).unwrap().unwrap().caption, "original");
    assert_eq!((count(&db, "reels"), count(&db, "jobs")), (2, 2));
}

#[test]
fn other_attachment_or_sender_is_not_a_duplicate_and_blanks_do_not_collide() {
    let db = db();
    let blank = |message: &str| NewReel {
        reel_video_id: Some(String::new()),
        source_url: Some("  ".into()),
        ..new_reel(message)
    };
    let a = insert(&db, &blank("m1"));
    insert(&db, &blank("m2"));
    insert(
        &db,
        &NewReel {
            attachment_index: 1,
            ..blank("m1")
        },
    );
    insert(
        &db,
        &NewReel {
            sender_id: "friend".into(),
            ..blank("m1")
        },
    );
    let reel = db.get_reel(a).unwrap().unwrap();
    assert_eq!((reel.reel_video_id, reel.source_url), (None, None));
}

#[test]
fn recent_by_category_order_offset_and_clamp() {
    let db = db();
    let all: Vec<i64> = (0..205).map(|i| add(&db, &format!("m{i}"))).collect();
    assert_eq!(ids(db.recent(2, 0).unwrap()), vec![all[204], all[203]]);
    assert_eq!(ids(db.recent(2, 2).unwrap()), vec![all[202], all[201]]);
    assert_eq!(db.recent(u32::MAX, 0).unwrap().len(), 200);
    assert!(db.recent(0, 0).unwrap().is_empty());
    assert!(db.recent(5, u32::MAX).unwrap().is_empty());
    assert_eq!(
        db.by_category(Category::Other, u32::MAX).unwrap().len(),
        200
    );
    assert!(db.by_category(Category::Food, 10).unwrap().is_empty());
    assert_eq!(db.places_to_geocode(u32::MAX).unwrap().len(), 0);
    assert_eq!(
        db.search(
            &SearchQuery {
                text: "reels",
                category: None
            },
            u32::MAX
        )
        .unwrap()
        .len(),
        200
    );
}

#[test]
fn save_extraction_replaces_everything_and_cleans_lists() {
    let db = db();
    let id = add(&db, "m1");
    let mut e = extraction(Category::Food, "Street chowmein");
    e.tags = vec![
        " Noodles ".into(),
        "noodles".into(),
        "".into(),
        "spicy".into(),
    ];
    e.keywords = vec!["hakka".into()];
    e.places = vec![
        place("Chang's", Some("Delhi")),
        place("  ", Some("Delhi")),
        place("chang's", Some("DELHI")),
        ExtractedPlace {
            name: "Stall".into(),
            city: Some(" ".into()),
            country: Some("India".into()),
        },
    ];
    assert!(db.save_extraction(id, "bhai ekdum mast", &e).unwrap());
    let reel = db.get_reel(id).unwrap().unwrap();
    assert_eq!(reel.status, ReelStatus::Ready);
    assert_eq!(reel.category, Category::Food);
    assert_eq!(reel.tags, vec!["Noodles", "spicy"]);
    assert_eq!(reel.keywords, vec!["hakka"]);
    assert_eq!(reel.transcript, "bhai ekdum mast");
    let names: Vec<_> = reel.places.iter().map(|p| p.name.as_str()).collect();
    assert_eq!(names, ["Chang's", "Stall"]);
    assert_eq!(reel.places[1].city, None);
    for text in [
        "noodle", "hakka", "mast", "chowmein", "chang", "india", "delhi",
    ] {
        assert_eq!(found(&db, text), [id], "{text}");
    }

    assert!(
        db.save_extraction(id, "", &extraction(Category::Travel, "Beach"))
            .unwrap()
    );
    for text in ["noodle", "hakka", "mast", "chowmein", "delhi"] {
        assert!(found(&db, text).is_empty(), "{text}");
    }
    assert_eq!(found(&db, "beach"), [id]);
    assert_eq!((count(&db, "places"), count(&db, "reels_fts")), (0, 1));
}

#[test]
fn oversized_extraction_is_bounded() {
    let db = db();
    let id = add(&db, "m1");
    let mut e = extraction(Category::Food, &"é".repeat(100_000));
    e.tags = (0..1000).map(|i| format!("t{i}")).collect();
    e.places = (0..1000).map(|i| place(&format!("p{i}"), None)).collect();
    db.save_extraction(id, &"क".repeat(200_000), &e).unwrap();
    let reel = db.get_reel(id).unwrap().unwrap();
    assert_eq!((reel.tags.len(), reel.places.len()), (MAX_TAGS, MAX_PLACES));
    assert!(reel.summary.len() <= MAX_TEXT && reel.transcript.len() <= MAX_TRANSCRIPT);
}

#[test]
fn reprocessing_keeps_place_ids_and_coordinates() {
    let db = db();
    let id = add(&db, "m1");
    let mut e = extraction(Category::Travel, "trip");
    e.places = vec![
        place("Fort", Some("Jaipur")),
        place("Nowhere", None),
        place("Lake", Some("Udaipur")),
    ];
    db.save_extraction(id, "", &e).unwrap();
    let pending = db.places_to_geocode(10).unwrap();
    assert_eq!(pending.len(), 3);
    db.set_place_location(pending[0].place_id, Some((26.9, 75.8)))
        .unwrap();
    db.set_place_location(pending[1].place_id, None).unwrap();

    e.places = vec![
        place("NOWHERE", None),
        place("fort", Some("jaipur")),
        place("Fort", Some("Agra")),
    ];
    db.save_extraction(id, "", &e).unwrap();
    let places = db.get_reel(id).unwrap().unwrap().places;
    assert_eq!(places.len(), 3);
    assert_eq!(places[0].id, pending[1].place_id);
    assert_eq!(places[1].id, pending[0].place_id);
    assert_eq!((places[1].lat, places[1].lon), (Some(26.9), Some(75.8)));
    assert_eq!(places[2].lat, None);
    // Only the new (name, city) pair still needs a lookup.
    let again = db.places_to_geocode(10).unwrap();
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].city.as_deref(), Some("Agra"));
    assert!(
        again[0].place_id > pending[2].place_id,
        "ids are never reused"
    );
    // A late answer for a place that was dropped goes nowhere.
    db.set_place_location(pending[2].place_id, Some((1.0, 1.0)))
        .unwrap();
    assert_eq!(db.map_places(None).unwrap().len(), 1);
}

#[test]
fn map_places_filters_and_rejects_bad_coordinates() {
    let db = db();
    let id = add(&db, "m1");
    let mut e = extraction(Category::Food, "momos");
    e.places = vec![
        place("A", Some("Delhi")),
        place("B", None),
        place("C", None),
    ];
    db.save_extraction(id, "", &e).unwrap();
    let pending = db.places_to_geocode(10).unwrap();
    db.set_place_location(pending[0].place_id, Some((28.6, 77.2)))
        .unwrap();
    db.set_place_location(pending[1].place_id, Some((f64::NAN, 1.0)))
        .unwrap();
    db.set_place_location(pending[2].place_id, Some((91.0, f64::INFINITY)))
        .unwrap();
    assert!(db.places_to_geocode(10).unwrap().is_empty());
    let map = db.map_places(None).unwrap();
    assert_eq!(map.len(), 1);
    assert_eq!((map[0].reel_id, map[0].name.as_str()), (id, "A"));
    assert_eq!((map[0].lat, map[0].lon), (28.6, 77.2));
    assert_eq!(map[0].summary, "momos");
    assert_eq!(db.map_places(Some(Category::Food)).unwrap().len(), 1);
    assert!(db.map_places(Some(Category::Travel)).unwrap().is_empty());
}

#[test]
fn by_place_is_case_insensitive_and_literal() {
    let db = db();
    let a = add(&db, "m1");
    let mut e = extraction(Category::Food, "x");
    e.places = vec![ExtractedPlace {
        name: "Café 100% Pure_Veg".into(),
        city: Some("ÎLE-DE-FRANCE".into()),
        country: Some("France".into()),
    }];
    db.save_extraction(a, "", &e).unwrap();
    let b = add(&db, "m2");
    e.places = vec![place("Back\\slash", Some("मुंबई"))];
    db.save_extraction(b, "", &e).unwrap();

    let by = |q: &str| ids(db.by_place(q, 10).unwrap());
    assert_eq!(by("île-de"), [a]);
    assert_eq!(by("  france "), [a]);
    assert_eq!(by("CAFÉ"), [a]);
    assert_eq!(by("मुंबई"), [b]);
    assert_eq!(by("100%"), [a]);
    assert_eq!(by("%"), [a]);
    assert_eq!(by("_"), [a]);
    assert_eq!(by("\\"), [b]);
    assert!(by("p%e").is_empty());
    assert!(by("fr_nce").is_empty());
    assert!(by("").is_empty() && by("   ").is_empty());
    assert!(by("' OR 1=1 --").is_empty());
    assert!(db.by_place("france", 0).unwrap().is_empty());
}

#[test]
fn set_category_locks_across_reprocessing() {
    let db = db();
    let id = add(&db, "m1");
    assert!(db.set_category(id, Category::Fitness).unwrap());
    db.save_extraction(id, "", &extraction(Category::Food, "s"))
        .unwrap();
    db.requeue(id).unwrap();
    db.save_extraction(id, "", &extraction(Category::Travel, "s"))
        .unwrap();
    let reel = db.get_reel(id).unwrap().unwrap();
    assert_eq!(reel.category, Category::Fitness);
    assert!(reel.category_locked);
    assert_eq!(ids(db.by_category(Category::Fitness, 5).unwrap()), [id]);
    assert!(!db.set_category(id + 1, Category::Food).unwrap());
}

#[test]
fn stats_counts() {
    let db = db();
    assert_eq!(db.stats().unwrap().total, 0);
    let a = add(&db, "m1");
    let b = add(&db, "m2");
    let c = add(&db, "m3");
    add(&db, "m4");
    let mut e = extraction(Category::Food, "s");
    e.places = vec![place("A", None)];
    db.save_extraction(a, "", &e).unwrap();
    db.save_extraction(b, "", &extraction(Category::Food, "s"))
        .unwrap();
    let jobs: Vec<Job> =
        std::iter::from_fn(|| db.claim_job(0, 100, &HashSet::new()).unwrap()).collect();
    let job = jobs.iter().find(|j| j.reel_id == c).unwrap();
    db.fail_job(job.id, "boom", None).unwrap();
    let stats = db.stats().unwrap();
    assert_eq!(
        (stats.total, stats.pending, stats.failed, stats.places),
        (4, 1, 1, 1)
    );
    assert_eq!(
        stats.by_category,
        vec![
            (Category::Food, 2),
            (Category::Other, 1),
            // The one that failed.
            (Category::Missed, 1)
        ]
    );
}

#[test]
fn jobs_are_claimed_once_in_order_and_leases_expire() {
    let db = db();
    let a = add(&db, "m1");
    let b = add(&db, "m2");
    let first = db.claim_job(1000, 60, &HashSet::new()).unwrap().unwrap();
    assert_eq!((first.reel_id, first.attempts), (a, 1));
    assert_eq!(
        db.claim_job(1000, 60, &HashSet::new())
            .unwrap()
            .unwrap()
            .reel_id,
        b
    );
    assert!(db.claim_job(1059, 60, &HashSet::new()).unwrap().is_none());
    let again = db.claim_job(1060, 60, &HashSet::new()).unwrap().unwrap();
    assert_eq!((again.id, again.attempts), (first.id, 2));
    db.release_jobs().unwrap();
    assert_eq!(
        db.claim_job(1061, i64::MAX, &HashSet::new())
            .unwrap()
            .unwrap()
            .attempts,
        3
    );
    db.complete_job(first.id).unwrap();
    db.complete_job(first.id).unwrap();
    assert_eq!(count(&db, "jobs"), 1);
}

#[test]
fn concurrent_claims_never_share_a_job() {
    let db = db();
    for i in 0..100 {
        add(&db, &format!("m{i}"));
    }
    let handles: Vec<_> = (0..8)
        .map(|_| {
            let db = db.clone();
            std::thread::spawn(move || {
                std::iter::from_fn(|| db.claim_job(10, 1000, &HashSet::new()).unwrap())
                    .map(|j| j.id)
                    .collect::<Vec<_>>()
            })
        })
        .collect();
    let claimed: Vec<i64> = handles
        .into_iter()
        .flat_map(|h| h.join().unwrap())
        .collect();
    assert_eq!(claimed.len(), 100);
    assert_eq!(claimed.iter().collect::<HashSet<_>>().len(), 100);
}

#[test]
fn fail_job_retries_or_gives_up() {
    let db = db();
    let id = add(&db, "m1");
    let job = db.claim_job(100, 60, &HashSet::new()).unwrap().unwrap();
    db.fail_job(job.id, &"é".repeat(5000), Some(500)).unwrap();
    assert!(db.claim_job(499, 60, &HashSet::new()).unwrap().is_none());
    db.release_jobs().unwrap();
    assert!(
        db.claim_job(499, 60, &HashSet::new()).unwrap().is_none(),
        "release keeps the backoff"
    );
    let job = db.claim_job(500, 60, &HashSet::new()).unwrap().unwrap();
    assert_eq!(job.attempts, 2);
    assert_eq!(
        db.get_reel(id).unwrap().unwrap().status,
        ReelStatus::Pending
    );
    db.fail_job(job.id, "no good", None).unwrap();
    assert_eq!(count(&db, "jobs"), 0);
    assert_eq!(db.get_reel(id).unwrap().unwrap().status, ReelStatus::Failed);
    db.fail_job(job.id, "again", None).unwrap();
    db.fail_job(9999, "unknown", Some(1)).unwrap();
}

#[test]
fn requeue_keeps_one_job_and_resets() {
    let db = db();
    let id = add(&db, "m1");
    assert!(!db.requeue(id + 1).unwrap());
    let old = db.claim_job(0, 100, &HashSet::new()).unwrap().unwrap();
    assert!(db.requeue(id).unwrap());
    assert!(db.requeue(id).unwrap());
    assert_eq!(count(&db, "jobs"), 1);
    // The worker that held the old job cannot finish or fail the new one.
    db.complete_job(old.id).unwrap();
    db.fail_job(old.id, "late", None).unwrap();
    let new = db.claim_job(0, 100, &HashSet::new()).unwrap().unwrap();
    assert!(new.id != old.id && new.attempts == 1);
    db.fail_job(new.id, "x", None).unwrap();
    assert!(db.requeue(id).unwrap());
    assert_eq!(
        db.get_reel(id).unwrap().unwrap().status,
        ReelStatus::Pending
    );
    assert_eq!(count(&db, "jobs"), 1);
}

#[test]
fn a_reel_deleted_during_processing_stays_deleted() {
    let db = db();
    let id = add(&db, "m1");
    let mut e = extraction(Category::Food, "ramen");
    e.places = vec![place("Shop", Some("Tokyo"))];
    db.save_extraction(id, "", &e).unwrap();
    db.requeue(id).unwrap();
    let job = db.claim_job(0, 100, &HashSet::new()).unwrap().unwrap();
    let place_id = db.places_to_geocode(1).unwrap()[0].place_id;

    assert_eq!(db.delete_reel(id).unwrap().count, 1);

    assert!(!db.set_media(id, Some("v.mp4"), None).unwrap());
    assert!(!db.save_extraction(id, "t", &e).unwrap());
    assert!(!db.set_category(id, Category::Tech).unwrap());
    assert!(!db.requeue(id).unwrap());
    db.set_place_location(place_id, Some((1.0, 2.0))).unwrap();
    db.fail_job(job.id, "e", Some(0)).unwrap();
    db.complete_job(job.id).unwrap();
    for table in ["reels", "jobs", "places", "reels_fts"] {
        assert_eq!(count(&db, table), 0, "{table}");
    }
    assert!(found(&db, "ramen").is_empty());
    assert_eq!(db.delete_reel(id).unwrap(), Deleted::default());
    // The id is not handed to the next reel, so stale writes cannot reach it.
    let next = add(&db, "m2");
    assert!(next > id);
    assert!(!db.save_extraction(id, "t", &e).unwrap());
}

#[test]
fn unsending_deletes_every_reel_of_that_message() {
    let db = db();
    let a = add(&db, "mid-AAA");
    let b = insert(
        &db,
        &NewReel {
            attachment_index: 1,
            ..new_reel("mid-AAA")
        },
    );
    let c = add(&db, "mid-AAAB");
    let other = insert(
        &db,
        &NewReel {
            sender_id: "friend".into(),
            ..new_reel("mid-C")
        },
    );
    assert!(
        db.set_media(a, Some("videos/1.mp4"), Some("thumbs/1.jpg"))
            .unwrap()
    );
    assert!(db.set_media(b, None, Some("thumbs/2.jpg")).unwrap());
    let reel = db.get_reel(a).unwrap().unwrap();
    assert_eq!(reel.video_path.as_deref(), Some("videos/1.mp4"));
    assert_eq!(reel.thumbnail_path.as_deref(), Some("thumbs/1.jpg"));
    assert_eq!(db.delete_by_message("friend", "mid-AAA").unwrap().count, 0);
    let deleted = db.delete_by_message("owner", "mid-AAA").unwrap();
    assert_eq!(deleted.count, 2);
    assert_eq!(
        deleted.files,
        ["videos/1.mp4", "thumbs/1.jpg", "thumbs/2.jpg"]
    );
    assert_eq!(ids(db.recent(10, 0).unwrap()), [other, c]);
}

#[test]
fn single_values_and_geocoder_answers_are_kept() {
    let db = db();
    assert_eq!(db.kv_get("k").unwrap(), None);
    db.kv_set("k", "1").unwrap();
    db.kv_set("k", "2").unwrap();
    assert_eq!(db.kv_get("k").unwrap().as_deref(), Some("2"));

    assert_eq!(db.geocode_cache_get("q").unwrap(), None);
    db.geocode_cache_put("q", None).unwrap();
    assert_eq!(db.geocode_cache_get("q").unwrap(), Some(None));
    db.geocode_cache_put("q", Some((1.5, -2.5))).unwrap();
    assert_eq!(db.geocode_cache_get("q").unwrap(), Some(Some((1.5, -2.5))));
}

#[test]
fn a_poisoned_lock_does_not_stop_the_service() {
    let db = db();
    let clone = db.clone();
    let result = std::thread::spawn(move || {
        let conn = clone.lock();
        conn.execute_batch("BEGIN; INSERT INTO kv VALUES ('half', 'done')")
            .unwrap();
        panic!("boom");
    })
    .join();
    assert!(result.is_err());
    assert_eq!(db.kv_get("half").unwrap(), None);
    add(&db, "m1");
}

#[test]
fn file_database_persists_and_is_private() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested/data/reel.db");
    let id = {
        let db = Db::open(&path).unwrap();
        let id = add(&db, "m1");
        db.save_extraction(id, "", &extraction(Category::Food, "vada pav"))
            .unwrap();
        db.kv_set("k", "v").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode =
                |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&path), 0o600);
            assert_eq!(mode(path.parent().unwrap()), 0o700);
            for suffix in ["-wal", "-shm"] {
                let side = path.with_file_name(format!("reel.db{suffix}"));
                assert_eq!(mode(&side), 0o600, "{suffix}");
            }
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        }
        let conn = db.lock();
        let pragma = |name: &str| -> i64 {
            conn.query_row(&format!("PRAGMA {name}"), [], |r| r.get(0))
                .unwrap()
        };
        assert_eq!(pragma("foreign_keys"), 1);
        assert_eq!(pragma("secure_delete"), 1);
        assert_eq!(pragma("busy_timeout"), 5000);
        assert_eq!(pragma("user_version"), 8);
        id
    };
    let db = Db::open(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    assert_eq!(found(&db, "vada"), [id]);
    assert_eq!(db.kv_get("k").unwrap().as_deref(), Some("v"));
    assert_eq!(
        db.claim_job(0, 10, &HashSet::new())
            .unwrap()
            .unwrap()
            .reel_id,
        id
    );
    // A second handle on the same file, as a CLI command would open.
    let other = Db::open(&path).unwrap();
    assert!(other.claim_job(0, 10, &HashSet::new()).unwrap().is_none());
    add(&other, "m2");
    assert_eq!(db.stats().unwrap().total, 2);
}

#[test]
fn deleted_text_does_not_survive_in_the_files() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("d/reel.db");
    let db = Db::open(&path).unwrap();
    let id = insert(
        &db,
        &NewReel {
            caption: "zzqsecretcaption".into(),
            ..new_reel("m1")
        },
    );
    db.delete_reel(id).unwrap();
    for entry in std::fs::read_dir(path.parent().unwrap()).unwrap() {
        let bytes = std::fs::read(entry.unwrap().path()).unwrap();
        assert!(!bytes.windows(10).any(|w| w == b"zzqsecretc"));
    }
}

#[test]
fn a_newer_schema_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("d/reel.db");
    Db::open(&path)
        .unwrap()
        .lock()
        .execute_batch("PRAGMA user_version = 99")
        .unwrap();
    assert!(Db::open(&path).is_err());
}

#[test]
fn opening_a_directory_fails_without_touching_it() {
    let dir = tempfile::tempdir().unwrap();
    let sub = dir.path().join("sub");
    std::fs::create_dir(&sub).unwrap();
    let before = std::fs::metadata(&sub).unwrap().permissions();
    assert!(Db::open(&sub).is_err());
    assert_eq!(std::fs::metadata(&sub).unwrap().permissions(), before);
}

#[test]
fn only_a_failed_reel_takes_a_fresh_url() {
    let db = db();
    let id = add(&db, "revive");
    let url = Some("https://cdn.example/new");
    assert!(!db.revive_failed(id, url, true).unwrap());
    assert!(!db.revive_failed(id + 100, url, true).unwrap());

    let job = db
        .claim_job(crate::types::now(), 60, &HashSet::new())
        .unwrap()
        .unwrap();
    db.fail_job(job.id, "expired", None).unwrap();
    assert!(db.revive_failed(id, url, true).unwrap());

    let reel = db.get_reel(id).unwrap().unwrap();
    assert_eq!(reel.status, crate::types::ReelStatus::Pending);
    assert_eq!(reel.source_url.as_deref(), Some("https://cdn.example/new"));
    assert_eq!(count(&db, "jobs"), 1);
}

#[test]
fn a_live_processes_lease_is_left_alone_and_a_dead_ones_taken() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("d/reel.db");
    let server = Db::open(&path).unwrap();
    let id = add(&server, "m1");
    // A second handle stands in for another process, as `flock` treats it.
    let other = Db::open(&path).unwrap();
    assert!(
        other
            .claim_job(100, 4200, &HashSet::new())
            .unwrap()
            .is_some()
    );

    server.release_jobs().unwrap();
    assert!(
        server
            .claim_job(100, 4200, &HashSet::new())
            .unwrap()
            .is_none()
    );
    assert!(matches!(
        server.take_reel(id, 100, 60).unwrap(),
        Taken::Busy
    ));

    // It ends without releasing anything, as after Ctrl-C.
    let owner = other.owner.id.clone();
    drop(other);
    assert!(!server.owner.is_alive(&owner));
    let job = server
        .claim_job(100, 4200, &HashSet::new())
        .unwrap()
        .expect("taken over");
    assert_eq!((job.reel_id, job.attempts), (id, 2));
    assert!(matches!(
        server.take_reel(id + 1, 100, 60).unwrap(),
        Taken::Missing
    ));
}

#[test]
fn a_reel_added_with_its_job_held_is_not_claimable() {
    let db = db();
    let (outcome, job) = db.insert_reel_held(&new_reel("m1"), 100, 60).unwrap();
    assert!(matches!(outcome, InsertOutcome::Inserted(_)));
    assert!(job.is_some());
    assert!(db.claim_job(100, 60, &HashSet::new()).unwrap().is_none());
    let (again, job) = db.insert_reel_held(&new_reel("m1"), 100, 60).unwrap();
    assert!(matches!(again, InsertOutcome::Duplicate(_)) && job.is_none());
}

#[test]
fn a_version_one_database_is_upgraded_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("v1.db");
    {
        let conn = rusqlite::Connection::open(&path).unwrap();
        conn.execute_batch(super::schema::V1).unwrap();
        conn.execute_batch(
            "INSERT INTO reels (sender_id, message_id, attachment_index, note, created_at)
             VALUES ('owner', 'old-mid', 0, 'old words', 1);
             INSERT INTO jobs (reel_id) VALUES (1);
             INSERT INTO reels (sender_id, message_id, attachment_index, created_at)
             VALUES ('friend', 'a', 0, 2), ('owner', 'b', 0, 3), ('friend', 'c', 0, 4);
             PRAGMA user_version = 1;",
        )
        .unwrap();
    }
    let db = Db::open(&path).unwrap();
    let friend = db.library("friend");
    assert_eq!(friend.numbered(2).unwrap().unwrap().message_id, "c");
    assert_eq!(db.library("owner").numbered(2).unwrap().unwrap().id, 3);
    let job = db.claim_job(0, 60, &HashSet::new()).unwrap().unwrap();
    assert!(
        db.complete_job(job.id).unwrap().notify,
        "it was still unannounced"
    );
    assert_eq!(db.delete_by_message("owner", "old-mid").unwrap().count, 1);
}

#[test]
fn spelling_help_does_not_swap_real_words() {
    let db = db();
    for (message, summary) in [
        ("1", "cosy cafe"),
        ("2", "Raipur market"),
        ("3", "peach orchard"),
        ("4", "chow mein in Delhi"),
        ("5", "old temple in Delhi"),
        ("6", "Chandni Chowk jalebi"),
        ("7", "chowmein stall in Delhi"),
    ] {
        let id = add(&db, message);
        db.save_extraction(id, "", &extraction(Category::Other, summary))
            .unwrap();
    }
    for absent in ["cake", "jaipur", "beach"] {
        assert!(found(&db, absent).is_empty(), "{absent}");
    }
    // Either spelling finds both, and never "Chowk".
    for dish in ["chow mein", "chowmein", "chowmien delhi"] {
        let mut hits = found(&db, dish);
        hits.truncate(2);
        hits.sort_unstable();
        assert_eq!(hits, [4, 7], "{dish}");
    }
}
