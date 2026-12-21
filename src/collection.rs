//! Pure collection queries. Filters never rewrite metadata or alter album order.
use crate::model::{Album, Track};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
    rc::Rc,
};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Filter {
    pub genre: String,
    pub year: String,
    pub original_year: bool,
    pub quality: u32,
    pub favorites: bool,
    pub sort: u32,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilterCatalog {
    pub genres: Vec<String>,
    pub years: Vec<String>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub filter: Filter,
    pub cover_size: u32,
    pub lyrics_size: u32,
    pub lyrics_width: u32,
    pub meter: bool,
    pub history: bool,
    pub output: String,
    pub clock: u32,
    pub gallery_pages: BTreeMap<PathBuf, String>,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            filter: Filter::default(),
            cover_size: 1,
            lyrics_size: 19,
            lyrics_width: 64,
            meter: false,
            history: false,
            output: String::new(),
            clock: 0,
            gallery_pages: BTreeMap::new(),
        }
    }
}
pub fn year(date: &str) -> &str {
    date.get(..4)
        .filter(|s| s.bytes().all(|b| b.is_ascii_digit()))
        .unwrap_or("")
}
impl Filter {
    pub fn is_active(&self) -> bool {
        !self.genre.is_empty() || !self.year.is_empty() || self.quality != 0 || self.favorites
    }
    pub fn summary(&self) -> String {
        let mut parts = Vec::new();
        if !self.genre.is_empty() {
            parts.push(self.genre.clone());
        }
        if !self.year.is_empty() {
            if self.original_year {
                parts.push(format!("Original {}", self.year));
            } else {
                parts.push(self.year.clone());
            }
        }
        match self.quality {
            1 => parts.push("Hi-Res".into()),
            2 => parts.push("Up to 16/48".into()),
            _ => {}
        }
        if self.favorites {
            parts.push("Favorites".into());
        }
        parts.join(" · ")
    }
    pub fn accepts(&self, track: &Track, favorites: &HashSet<PathBuf>) -> bool {
        let date = if self.original_year {
            &track.original_date
        } else {
            &track.date
        };
        (self.genre.is_empty()
            || track
                .genres
                .iter()
                .any(|g| g.eq_ignore_ascii_case(&self.genre)))
            && (self.year.is_empty() || year(date) == self.year)
            && (self.quality == 0
                || if self.quality == 1 {
                    track.high_res()
                } else {
                    !track.high_res()
                })
            && (!self.favorites || favorites.contains(&track.path))
    }
    pub fn albums(
        &self,
        albums: &[Rc<Album>],
        favorites: &HashSet<PathBuf>,
        query: &str,
    ) -> Vec<Rc<Album>> {
        let query_lower = query.to_lowercase();
        let terms: Vec<&str> = query_lower.split_whitespace().collect();
        let active = self.is_active();
        let mut selected: Vec<_> = albums
            .iter()
            .filter(|a| {
                terms.iter().all(|term| a.search_key.contains(term))
                    && (!active || a.tracks.iter().any(|t| self.accepts(t, favorites)))
            })
            .cloned()
            .collect();
        selected.sort_by(|a, b| match self.sort {
            1 => a
                .title_lower
                .cmp(&b.title_lower)
                .then_with(|| a.artist_lower.cmp(&b.artist_lower))
                .then_with(|| year(&a.year).cmp(year(&b.year)))
                .then_with(|| a.key.cmp(&b.key)),
            2 => {
                let ay = year(&a.year);
                let by = year(&b.year);
                ay.is_empty()
                    .cmp(&by.is_empty())
                    .then_with(|| ay.cmp(by))
                    .then_with(|| a.artist_lower.cmp(&b.artist_lower))
                    .then_with(|| a.title_lower.cmp(&b.title_lower))
                    .then_with(|| a.key.cmp(&b.key))
            }
            3 => {
                let ay = year(&a.original_year);
                let by = year(&b.original_year);
                ay.is_empty()
                    .cmp(&by.is_empty())
                    .then_with(|| ay.cmp(by))
                    .then_with(|| a.artist_lower.cmp(&b.artist_lower))
                    .then_with(|| a.title_lower.cmp(&b.title_lower))
                    .then_with(|| a.key.cmp(&b.key))
            }
            _ => a
                .artist_lower
                .cmp(&b.artist_lower)
                .then_with(|| year(&a.year).cmp(year(&b.year)))
                .then_with(|| a.title_lower.cmp(&b.title_lower))
                .then_with(|| a.key.cmp(&b.key)),
        });
        selected
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dates_are_not_invented_and_filters_keep_album_order() {
        let a = Track {
            date: "2002".into(),
            original_date: "1978-05".into(),
            genres: vec!["Jazz".into()],
            path: "one".into(),
            ..Default::default()
        };
        let b = Track {
            path: "two".into(),
            bits: 24,
            ..a.clone()
        };
        let album = Album::new(
            "a".into(),
            "A".into(),
            "B".into(),
            "2002".into(),
            "1978".into(),
            vec![a.clone(), b.clone(), a.clone()],
        );
        let f = Filter {
            year: "1978".into(),
            original_year: true,
            quality: 1,
            genre: "jazz".into(),
            ..Default::default()
        };
        assert!(!f.accepts(&a, &HashSet::new()));
        assert!(f.accepts(&b, &HashSet::new()));
        assert_eq!(
            f.albums(&[Rc::new(album)], &HashSet::new(), "A")[0].tracks,
            [a.clone(), b, a]
        );
        assert_eq!(year("19"), "");
        assert_eq!(year("unknown"), "");
    }
}
