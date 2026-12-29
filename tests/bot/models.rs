//! Several models side by side, and what happens when one fails.

use super::*;

/// An API that refuses every request, as with a bad key or no credit.
struct Refused;

#[async_trait]
impl Extractor for Refused {
    async fn extract(&self, _input: ExtractionInput<'_>) -> Result<Extraction, StageError> {
        Err(StageError::permanent(std::io::Error::other("401")))
    }
}

#[tokio::test]
async fn keyword_rules_stand_in_for_a_failing_model() {
    let h = harness_with(|_| {}, |_| Arc::new(Refused));
    h.deliver(OWNER, reel("m1", "1", "street chowmein")).await;
    let said = h.work().await;
    assert!(said[0].contains("\nFind it in "), "{said:?}");
    assert_eq!(
        h.app.db.get_reel(1).unwrap().unwrap().status,
        ReelStatus::Ready
    );
}

/// Has no allowance left, then a new one.
struct UsedUp(Mutex<u32>);

#[async_trait]
impl Extractor for UsedUp {
    async fn extract(&self, _input: ExtractionInput<'_>) -> Result<Extraction, StageError> {
        let mut left = self.0.lock().unwrap();
        if *left == 0 {
            return Ok(Extraction {
                category: Category::Food,
                title: String::new(),
                summary: "seen the next day".into(),
                tags: vec![],
                keywords: vec![],
                places: vec![],
            });
        }
        *left -= 1;
        // A minute ago, so that the test need not wait for tomorrow.
        Err(StageError::Later(
            now() - 60,
            std::io::Error::other("used up").into(),
        ))
    }
}

#[tokio::test]
async fn a_used_up_allowance_puts_reels_off_instead_of_guessing() {
    let h = harness_with(|_| {}, |_| Arc::new(UsedUp(Mutex::new(8))));
    h.deliver(OWNER, reel("m1", "1", "best chowmein")).await;
    // More often than a failing job may be tried.
    for i in 0..8 {
        assert!(worker::run_one(&h.app, 0).await.unwrap());
        let said = h.messenger.take();
        if i == 0 {
            assert!(said[0].contains("within a day"), "{said:?}");
        } else {
            assert!(said.is_empty(), "told once: {said:?}");
        }
        assert_eq!(h.get(1).status, ReelStatus::Pending);
    }
    let said = h.work().await;
    assert!(said[0].contains("\nFind it in "), "{said:?}");
    assert_eq!(h.get(1).summary, "seen the next day");
    assert_eq!(h.fetcher.urls.lock().unwrap().len(), 1, "downloaded once");
}

/// Answers with its name, unless it is told to fail. Can wait for the other model.
struct Model {
    name: &'static str,
    failure: fn() -> Option<StageError>,
    meet: Option<Arc<tokio::sync::Barrier>>,
    asked: Arc<Mutex<Vec<&'static str>>>,
}

#[async_trait]
impl Extractor for Model {
    async fn extract(&self, _input: ExtractionInput<'_>) -> Result<Extraction, StageError> {
        self.asked.lock().unwrap().push(self.name);
        if let Some(meet) = &self.meet {
            meet.wait().await;
        }
        match (self.failure)() {
            Some(error) => Err(error),
            None => Ok(Extraction {
                category: Category::Food,
                title: String::new(),
                summary: format!("seen by {}", self.name),
                tags: vec![],
                keywords: vec![],
                places: vec![],
            }),
        }
    }
}

type Asked = Arc<Mutex<Vec<&'static str>>>;

fn two_models(
    a: fn() -> Option<StageError>,
    b: fn() -> Option<StageError>,
    meet: Option<Arc<tokio::sync::Barrier>>,
) -> (Harness, Asked) {
    let asked = Asked::default();
    let h = harness_on(
        |_| {},
        |_| {
            [("a", a), ("b", b)]
                .map(|(name, failure)| {
                    let model = Model {
                        name,
                        failure,
                        meet: meet.clone(),
                        asked: asked.clone(),
                    };
                    Route::new(name, Arc::new(model), Arc::new(NoTranscriber))
                })
                .into()
        },
    );
    (h, asked)
}

fn used_up() -> Option<StageError> {
    let error = std::io::Error::other("used up").into();
    Some(StageError::Later(now() + 3600, error))
}

#[tokio::test]
async fn a_used_up_model_is_left_alone_while_the_other_works() {
    let (h, asked) = two_models(used_up, || None, None);
    for i in 1..=3 {
        h.deliver(OWNER, reel(&format!("m{i}"), &format!("{i}"), "momos"))
            .await;
    }
    let said = h.work().await;
    assert_eq!(said.len(), 3, "{said:?}");
    assert!(said.iter().all(|s| s.contains("\nFind it in ")), "{said:?}");
    assert_eq!(h.get(3).summary, "seen by b");
    assert_eq!(*asked.lock().unwrap(), ["a", "b", "b", "b"]);
}

#[tokio::test]
async fn a_reel_waits_only_when_every_model_is_used_up() {
    let (h, _) = two_models(used_up, used_up, None);
    h.deliver(OWNER, reel("m1", "1", "momos")).await;
    let said = h.work().await;
    assert!(said[0].contains("within a day"), "{said:?}");
    assert_eq!(h.get(1).status, ReelStatus::Pending);
    assert!(
        h.app
            .db
            .claim_job(now() + 3000, 60, &HashSet::new())
            .unwrap()
            .is_none()
    );
    assert!(
        h.app
            .db
            .claim_job(now() + 3700, 60, &HashSet::new())
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn a_model_that_fails_is_covered_at_once() {
    let down = || Some(StageError::transient(std::io::Error::other("503")));
    let (h, _) = two_models(down, || None, None);
    h.deliver(OWNER, reel("m1", "1", "momos")).await;
    let said = h.work().await;
    assert!(said[0].contains("\nFind it in food"), "{said:?}");
    assert_eq!(h.get(1).summary, "seen by b");
}

#[tokio::test]
async fn two_models_work_at_the_same_time() {
    // Each answers only once the other has been asked too.
    let meet = Arc::new(tokio::sync::Barrier::new(2));
    let (h, asked) = two_models(|| None, || None, Some(meet));
    for i in 1..=2 {
        h.deliver(OWNER, reel(&format!("m{i}"), &format!("{i}"), "momos"))
            .await;
    }
    let both = async { tokio::try_join!(worker::run_one(&h.app, 0), worker::run_one(&h.app, 1)) };
    let done = tokio::time::timeout(std::time::Duration::from_secs(30), both).await;
    assert_eq!(
        done.expect("one waited for the other").unwrap(),
        (true, true)
    );
    let mut asked = asked.lock().unwrap().clone();
    asked.sort_unstable();
    assert_eq!(asked, ["a", "b"]);
}

#[tokio::test]
async fn a_reel_queued_again_waits_for_the_worker_on_it() {
    let (h, _) = two_models(|| None, || None, None);
    h.deliver(OWNER, reel("m1", "1", "momos")).await;
    let other = h.app.clone();
    let taken = Arc::new(Mutex::new(None));
    let seen = taken.clone();
    *h.fetcher.during.lock().unwrap() = Some(Box::new(move || {
        other.db.requeue(1).unwrap();
        let app = other.clone();
        // The second worker, on a thread of its own.
        *seen.lock().unwrap() = Some(
            std::thread::spawn(move || {
                tokio::runtime::Runtime::new()
                    .unwrap()
                    .block_on(worker::run_one(&app, 1))
                    .unwrap()
            })
            .join()
            .unwrap(),
        );
    }));
    assert!(worker::run_one(&h.app, 0).await.unwrap());
    assert_eq!(*taken.lock().unwrap(), Some(false), "taken by both");
    assert!(worker::run_one(&h.app, 1).await.unwrap(), "still queued");
    assert_eq!(h.get(1).status, ReelStatus::Ready);
}
