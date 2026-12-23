//! Saved places as GeoJSON and KML.

use serde_json::{Value, json};

use crate::db::MapPlace;

use super::links;

fn mappable(p: &MapPlace) -> bool {
    p.lat.is_finite() && p.lon.is_finite() && p.lat.abs() <= 90.0 && p.lon.abs() <= 180.0
}

pub fn geojson(places: &[MapPlace]) -> Value {
    let features: Vec<Value> = places
        .iter()
        .filter(|p| mappable(p))
        .map(|p| {
            json!({
                "type": "Feature",
                "geometry": { "type": "Point", "coordinates": [p.lon, p.lat] },
                "properties": {
                    "place_id": p.place_id,
                    "reel_id": p.reel_id,
                    "name": p.name,
                    "city": p.city,
                    "category": p.category,
                    "summary": p.summary,
                    "url": p.source_url.as_deref().and_then(links::lasting),
                },
            })
        })
        .collect();
    json!({ "type": "FeatureCollection", "features": features })
}

/// Text made safe for an XML element: markup escaped, characters XML 1.0 cannot
/// hold at all dropped.
pub fn xml_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(c),
            '\u{20}'..='\u{D7FF}' | '\u{E000}'..='\u{FFFD}' | '\u{10000}'.. => out.push(c),
            _ => {}
        }
    }
    out
}

/// Map viewers render descriptions as HTML even after XML decoding, so angle
/// brackets from a reel must not survive as brackets.
fn description_text(s: &str) -> String {
    xml_text(&s.replace('<', "‹").replace('>', "›"))
}

pub fn kml(places: &[MapPlace]) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <kml xmlns=\"http://www.opengis.net/kml/2.2\"><Document><name>Saved reels</name>\n",
    );
    for p in places.iter().filter(|p| mappable(p)) {
        let mut description = format!("#{} {}: {}", p.reel_id, p.category.as_str(), p.summary);
        if let Some(link) = p.source_url.as_deref().and_then(links::lasting) {
            description.push('\n');
            description.push_str(&link);
        }
        let name = match &p.city {
            Some(city) => format!("{}, {city}", p.name),
            None => p.name.clone(),
        };
        out.push_str(&format!(
            "<Placemark><name>{}</name><description>{}</description><Point><coordinates>{},{}</coordinates></Point></Placemark>\n",
            xml_text(&name),
            description_text(&description),
            p.lon,
            p.lat,
        ));
    }
    out.push_str("</Document></kml>\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Category;

    fn place(name: &str, lat: f64) -> MapPlace {
        MapPlace {
            place_id: 1,
            reel_id: 2,
            name: name.into(),
            city: Some("A&B".into()),
            category: Category::Travel,
            summary: "<script>x</script> ]]> \u{0}\u{1b}\u{FFFF}ok".into(),
            source_url: Some("https://lookaside.fbsbx.com/x?sig=secret".into()),
            lat,
            lon: 73.8,
        }
    }

    #[test]
    fn kml_cannot_be_broken_by_reel_text() {
        let out = kml(&[place("</name><Placemark>\u{8}", 15.5)]);
        assert!(out.contains("&lt;/name&gt;&lt;Placemark&gt;, A&amp;B</name>"));
        assert_eq!(out.matches("<Placemark>").count(), 1);
        assert!(
            !out.contains("script&gt;") && !out.contains("<script"),
            "{out}"
        );
        assert!(!out.contains(['\u{0}', '\u{8}', '\u{1b}', '\u{FFFF}']));
        assert!(!out.contains("secret"), "temporary links are left out");
        assert!(out.contains("<coordinates>73.8,15.5</coordinates>"));
    }

    #[test]
    fn geojson_is_longitude_first_and_skips_nonsense() {
        let out = geojson(&[place("x", 15.5), place("y", f64::NAN), place("z", 99.0)]);
        assert_eq!(out["features"].as_array().map(Vec::len), Some(1));
        assert_eq!(
            out["features"][0]["geometry"]["coordinates"],
            json!([73.8, 15.5])
        );
        assert_eq!(out["features"][0]["properties"]["url"], Value::Null);
    }
}
