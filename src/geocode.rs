//! Place name to coordinates. Owned by the pipeline builder.

use std::time::Duration;

use anyhow::{Context, anyhow, bail};
use async_trait::async_trait;
use tokio::{sync::Mutex, time::Instant};

use crate::{error::StageError, types::truncate};

#[async_trait]
pub trait Geocoder: Send + Sync {
    async fn geocode(&self, query: &str) -> Result<Option<(f64, f64)>, StageError>;
}

/// OpenStreetMap Nominatim, at most one request per second.
pub struct Nominatim {
    http: reqwest::Client,
    search_url: url::Url,
}

/// Identifies the application, as the usage policy asks, without naming anyone.
const USER_AGENT: &str = "reel-bot/0.1";
/// A little over a second, so network jitter cannot bunch requests together.
const MIN_INTERVAL: Duration = Duration::from_millis(1100);
const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_QUERY_BYTES: usize = 300;
const MAX_BODY_BYTES: usize = 256 * 1024;

/// Start of the last request, shared by every instance in the process.
static LAST_REQUEST: Mutex<Option<Instant>> = Mutex::const_new(None);

impl Nominatim {
    pub fn new(base_url: &str) -> anyhow::Result<Self> {
        let base = base_url.trim().trim_end_matches('/');
        let search_url =
            url::Url::parse(&format!("{base}/search")).context("GEOCODER_BASE_URL is not a URL")?;
        if !matches!(search_url.scheme(), "http" | "https")
            || search_url.query().is_some()
            || search_url.fragment().is_some()
        {
            bail!("GEOCODER_BASE_URL must be a plain http or https URL");
        }
        let http = reqwest::Client::builder()
            .user_agent(USER_AGENT)
            .timeout(TIMEOUT)
            .connect_timeout(Duration::from_secs(5))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .context("cannot build the geocoder client")?;
        Ok(Self { http, search_url })
    }
}

#[derive(serde::Deserialize)]
struct Hit {
    lat: String,
    lon: String,
}

fn coordinate(value: &str, limit: f64) -> Option<f64> {
    value
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite() && v.abs() <= limit)
}

/// The request URL holds the query, which must stay out of logs.
fn network(e: reqwest::Error) -> StageError {
    StageError::Transient(anyhow::Error::new(e.without_url()).context("geocoder unreachable"))
}

#[async_trait]
impl Geocoder for Nominatim {
    async fn geocode(&self, query: &str) -> Result<Option<(f64, f64)>, StageError> {
        let cleaned: String = query
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        let query = truncate(cleaned.trim(), MAX_QUERY_BYTES).trim_end();
        if query.is_empty() {
            return Ok(None);
        }

        // Held across the request: the policy allows one request at a time.
        let mut last = LAST_REQUEST.lock().await;
        if let Some(previous) = *last {
            tokio::time::sleep_until(previous + MIN_INTERVAL).await;
        }
        *last = Some(Instant::now());

        let mut response = self
            .http
            .get(self.search_url.clone())
            .query(&[("format", "jsonv2"), ("limit", "1"), ("q", query)])
            .send()
            .await
            .map_err(network)?;
        let status = response.status();
        if !status.is_success() {
            let e = anyhow!("geocoder answered {status}");
            return Err(
                if status.is_server_error() || matches!(status.as_u16(), 408 | 429) {
                    StageError::Transient(e)
                } else {
                    StageError::Permanent(e)
                },
            );
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(network)? {
            if body.len() + chunk.len() > MAX_BODY_BYTES {
                return Err(StageError::Permanent(anyhow!(
                    "geocoder reply is too large"
                )));
            }
            body.extend_from_slice(&chunk);
        }
        drop(last);

        // A captive portal or a proxy error page is not a property of the query.
        let hits: Vec<Hit> = serde_json::from_slice(&body)
            .map_err(|e| StageError::Transient(anyhow!("geocoder reply is not valid: {e}")))?;
        let Some(hit) = hits.first() else {
            return Ok(None);
        };
        match (coordinate(&hit.lat, 90.0), coordinate(&hit.lon, 180.0)) {
            (Some(lat), Some(lon)) => Ok(Some((lat, lon))),
            _ => Err(StageError::Permanent(anyhow!(
                "geocoder returned impossible coordinates"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::{
        Mock, MockServer, ResponseTemplate,
        matchers::{header, method, path, query_param},
    };

    async fn server(response: ResponseTemplate) -> MockServer {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(response)
            .mount(&server)
            .await;
        server
    }

    async fn ask(response: ResponseTemplate) -> Result<Option<(f64, f64)>, StageError> {
        let server = server(response).await;
        Nominatim::new(&server.uri())
            .unwrap()
            .geocode("Manali, India")
            .await
    }

    fn json(body: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_raw(body, "application/json")
    }

    #[tokio::test]
    async fn sends_the_expected_request() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/search"))
            .and(query_param("format", "jsonv2"))
            .and(query_param("limit", "1"))
            .and(query_param("q", "Chandni Chowk & दिल्ली?#"))
            .and(header("user-agent", "reel-bot/0.1"))
            .respond_with(json(r#"[{"lat":"28.65","lon":"77.23","name":"x"}]"#))
            .expect(1)
            .mount(&server)
            .await;
        let geocoder = Nominatim::new(&format!("{}/", server.uri())).unwrap();
        let found = geocoder
            .geocode("  Chandni Chowk & दिल्ली?#\n")
            .await
            .unwrap();
        assert_eq!(found, Some((28.65, 77.23)));
        assert_eq!(geocoder.geocode(" \n ").await.unwrap(), None);
    }

    #[tokio::test]
    async fn nothing_found() {
        assert_eq!(ask(json("[]")).await.unwrap(), None);
    }

    #[tokio::test]
    async fn bad_coordinates_and_bodies() {
        for body in [
            r#"[{"lat":"91","lon":"0"}]"#,
            r#"[{"lat":"0","lon":"181"}]"#,
            r#"[{"lat":"NaN","lon":"0"}]"#,
            r#"[{"lat":"inf","lon":"0"}]"#,
        ] {
            assert!(
                matches!(ask(json(body)).await, Err(StageError::Permanent(_))),
                "{body}"
            );
        }
        assert!(matches!(
            ask(json("<html>")).await,
            Err(StageError::Transient(_))
        ));
        let huge = "x".repeat(MAX_BODY_BYTES + 1);
        assert!(matches!(
            ask(json(&huge)).await,
            Err(StageError::Permanent(_))
        ));
    }

    #[tokio::test]
    async fn statuses_are_classified() {
        for (status, transient) in [
            (429, true),
            (500, true),
            (503, true),
            (400, false),
            (403, false),
        ] {
            let err = ask(ResponseTemplate::new(status)).await.unwrap_err();
            assert_eq!(err.is_transient(), transient, "{status}");
        }
    }

    #[tokio::test]
    async fn redirects_are_not_followed() {
        let other = server(json(r#"[{"lat":"1","lon":"2"}]"#)).await;
        let moved =
            ResponseTemplate::new(302).insert_header("location", format!("{}/search", other.uri()));
        assert!(ask(moved).await.is_err());
        assert!(other.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn network_errors_are_transient_and_hide_the_query() {
        let geocoder = Nominatim::new("http://127.0.0.1:1").unwrap();
        let err = geocoder.geocode("secretplace").await.unwrap_err();
        assert!(err.is_transient());
        assert!(!format!("{err} {err:?}").contains("secretplace"));
    }

    #[tokio::test]
    async fn concurrent_callers_are_spaced_out() {
        let server = server(json("[]")).await;
        let a = Nominatim::new(&server.uri()).unwrap();
        let b = Nominatim::new(&server.uri()).unwrap();
        let started = Instant::now();
        let (x, y, z) = tokio::join!(a.geocode("a"), b.geocode("b"), a.geocode("c"));
        x.unwrap();
        y.unwrap();
        z.unwrap();
        assert!(started.elapsed() >= Duration::from_secs(2));
    }

    #[test]
    fn rejects_odd_base_urls() {
        for bad in ["ftp://x.org", "nonsense", "https://x.org?k=1"] {
            assert!(Nominatim::new(bad).is_err(), "{bad}");
        }
    }
}
