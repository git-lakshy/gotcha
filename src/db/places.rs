//! Places named in reels, and what the geocoder said about them.

use std::collections::HashSet;

use rusqlite::{OptionalExtension, Transaction, params};

use super::{
    Db, MAX_LIMIT,
    reels::{category_column, clean},
    text,
};
use crate::types::{Category, ExtractedPlace};

pub(super) const MAX_PLACES: usize = 50;

#[derive(Debug, Clone)]
pub struct PendingPlace {
    pub place_id: i64,
    pub name: String,
    pub city: Option<String>,
    pub country: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct MapPlace {
    pub place_id: i64,
    pub reel_id: i64,
    pub name: String,
    pub city: Option<String>,
    pub category: Category,
    pub summary: String,
    pub source_url: Option<String>,
    pub lat: f64,
    pub lon: f64,
}

impl Db {
    /// Places never geocoded, oldest first.
    pub fn places_to_geocode(&self, limit: u32) -> anyhow::Result<Vec<PendingPlace>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT id, name, city, country FROM places WHERE geocoded = 0 ORDER BY id LIMIT ?1",
        )?;
        let rows = stmt.query_map([limit.min(MAX_LIMIT)], |r| {
            Ok(PendingPlace {
                place_id: r.get(0)?,
                name: r.get(1)?,
                city: r.get(2)?,
                country: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Records the result; `None` means looked up and not found, so it is not retried.
    pub fn set_place_location(
        &self,
        place_id: i64,
        location: Option<(f64, f64)>,
    ) -> anyhow::Result<()> {
        let (lat, lon) = coordinates(location);
        self.lock().execute(
            "UPDATE places SET lat = ?2, lon = ?3, geocoded = 1 WHERE id = ?1",
            params![place_id, lat, lon],
        )?;
        Ok(())
    }

    pub fn map_places(&self, category: Option<Category>) -> anyhow::Result<Vec<MapPlace>> {
        let conn = self.lock();
        let mut stmt = conn.prepare(
            "SELECT p.id, p.reel_id, p.name, p.city, r.category, r.summary, r.source_url,
                    p.lat, p.lon
               FROM places p JOIN reels r ON r.id = p.reel_id
              WHERE p.lat IS NOT NULL AND p.lon IS NOT NULL
                AND (?1 IS NULL OR r.category = ?1)
                AND (?2 IS NULL OR r.sender_id = ?2)
              ORDER BY r.created_at DESC, r.id DESC, p.position, p.id",
        )?;
        let rows = stmt.query_map(params![category.map(Category::as_str), self.only()], |r| {
            Ok(MapPlace {
                place_id: r.get(0)?,
                reel_id: r.get(1)?,
                name: r.get(2)?,
                city: r.get(3)?,
                category: category_column(r, 4)?,
                summary: r.get(5)?,
                source_url: r.get(6)?,
                lat: r.get(7)?,
                lon: r.get(8)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    /// Outer `None`: never looked up. Inner `None`: looked up, not found.
    pub fn geocode_cache_get(&self, query: &str) -> anyhow::Result<Option<Option<(f64, f64)>>> {
        let found = self
            .lock()
            .query_row(
                "SELECT lat, lon FROM geocode_cache WHERE query = ?1",
                [query],
                |r| {
                    let lat: Option<f64> = r.get(0)?;
                    let lon: Option<f64> = r.get(1)?;
                    Ok(lat.zip(lon))
                },
            )
            .optional()?;
        Ok(found)
    }

    #[cfg(test)]
    pub fn geocode_cache_put(
        &self,
        query: &str,
        location: Option<(f64, f64)>,
    ) -> anyhow::Result<()> {
        let (lat, lon) = coordinates(location);
        self.lock().execute(
            "INSERT INTO geocode_cache (query, lat, lon) VALUES (?1, ?2, ?3)
             ON CONFLICT (query) DO UPDATE SET lat = excluded.lat, lon = excluded.lon",
            params![query, lat, lon],
        )?;
        Ok(())
    }

    pub fn geocode_cache_put_for(
        &self,
        place_id: i64,
        query: &str,
        location: Option<(f64, f64)>,
    ) -> anyhow::Result<()> {
        let (lat, lon) = coordinates(location);
        // Nothing is cached for a place deleted while it was being looked up.
        self.lock().execute(
            "INSERT INTO geocode_cache (query, lat, lon)
             SELECT ?1, ?2, ?3 WHERE EXISTS (SELECT 1 FROM places WHERE id = ?4)
             ON CONFLICT (query) DO UPDATE SET lat = excluded.lat, lon = excluded.lon",
            params![query, lat, lon, place_id],
        )?;
        Ok(())
    }
}

/// Makes `places` the reel's places. A place with the same name and city as before
/// keeps its id and geocoding result.
pub(super) fn replace_places(
    tx: &Transaction<'_>,
    reel_id: i64,
    places: &[ExtractedPlace],
) -> anyhow::Result<()> {
    let mut old: Vec<(i64, String, String)> = {
        let mut stmt = tx.prepare(
            "SELECT id, name_fold, city_fold FROM places WHERE reel_id = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map([reel_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<Result<_, _>>()?
    };
    let mut seen = HashSet::new();
    let mut position = 0i64;
    for place in places {
        let Some(name) = clean(Some(&place.name)) else {
            continue;
        };
        let city = clean(place.city.as_deref());
        let country = clean(place.country.as_deref());
        let name_fold = text::fold(&name);
        let city_fold = text::fold(city.as_deref().unwrap_or_default());
        let country_fold = text::fold(country.as_deref().unwrap_or_default());
        if name_fold.is_empty() || !seen.insert((name_fold.clone(), city_fold.clone())) {
            continue;
        }
        let kept = old
            .iter()
            .position(|(_, n, c)| *n == name_fold && *c == city_fold)
            .map(|i| old.swap_remove(i).0);
        if let Some(id) = kept {
            tx.execute(
                "UPDATE places SET position = ?2, name = ?3, city = ?4, country = ?5,
                        country_fold = ?6 WHERE id = ?1",
                params![id, position, name, city, country, country_fold],
            )?;
        } else {
            tx.execute(
                "INSERT INTO places (reel_id, position, name, city, country,
                                     name_fold, city_fold, country_fold)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    reel_id,
                    position,
                    name,
                    city,
                    country,
                    name_fold,
                    city_fold,
                    country_fold
                ],
            )?;
        }
        position += 1;
        if seen.len() == MAX_PLACES {
            break;
        }
    }
    for (id, _, _) in old {
        tx.execute("DELETE FROM places WHERE id = ?1", [id])?;
    }
    Ok(())
}

pub(super) fn prune_geocode_cache(tx: &Transaction<'_>) -> anyhow::Result<()> {
    let used: HashSet<String> = {
        let mut stmt = tx.prepare("SELECT name, city, country FROM places")?;
        let rows = stmt.query_map([], |r| {
            Ok(text::place_query(
                &r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?.as_deref(),
                r.get::<_, Option<String>>(2)?.as_deref(),
            ))
        })?;
        rows.filter_map(Result::transpose)
            .map(|q| q.map(|q| q.to_lowercase()))
            .collect::<Result<_, _>>()?
    };
    let cached: Vec<String> = {
        let mut stmt = tx.prepare("SELECT query FROM geocode_cache")?;
        let rows = stmt.query_map([], |r| r.get(0))?;
        rows.collect::<Result<_, _>>()?
    };
    for query in cached.iter().filter(|q| !used.contains(*q)) {
        tx.execute("DELETE FROM geocode_cache WHERE query = ?1", [query])?;
    }
    Ok(())
}

/// Splits a location into columns; anything off the globe counts as not found.
fn coordinates(location: Option<(f64, f64)>) -> (Option<f64>, Option<f64>) {
    location
        .filter(|(lat, lon)| (-90.0..=90.0).contains(lat) && (-180.0..=180.0).contains(lon))
        .unzip()
}
