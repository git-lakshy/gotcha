//! Places named in reels.

use std::collections::HashSet;

use rusqlite::{Transaction, params};

use super::{reels::clean, text};
use crate::types::ExtractedPlace;

pub(super) const MAX_PLACES: usize = 50;

/// Makes `places` the reel's places. A place with the same name and city as before
/// keeps its id.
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
