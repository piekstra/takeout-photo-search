//! Places without a network: the GeoNames towns of over 1,000 inhabitants,
//! built into the binary (`scripts/build_gazetteer.py`).

use std::io::Read;
use std::sync::OnceLock;

use flate2::read::GzDecoder;

static TABLE: &[u8] = include_bytes!("../assets/places.tsv.gz");

/// The table's checksum, which gzip keeps in its last 8 bytes.
pub fn table_sum() -> u32 {
    let sum = TABLE
        .len()
        .checked_sub(8)
        .and_then(|at| TABLE.get(at..at + 4));
    sum.and_then(|b| b.try_into().ok())
        .map_or(0, u32::from_le_bytes)
}

/// Farther than this from every town, a position gets no town name.
const NAMED_WITHIN_KM: f64 = 100.0;
const EARTH_KM: f64 = 6371.0;

#[derive(Debug, Clone)]
pub struct Town {
    pub name: String,
    pub lat: f64,
    pub lon: f64,
    pub country_code: String,
    region: Option<usize>,
    zone: usize,
}

#[derive(Debug, Clone)]
pub struct Region {
    pub country_code: String,
    pub code: String,
    pub name: String,
}

#[derive(Debug)]
pub struct Gazetteer {
    pub countries: Vec<(String, String)>,
    pub regions: Vec<Region>,
    zones: Vec<String>,
    /// Ordered by latitude.
    pub towns: Vec<Town>,
}

/// Where a position is, in words.
#[derive(Debug, Clone, PartialEq)]
pub struct Named {
    /// None out at sea and in other empty places.
    pub place: Option<String>,
    pub region: Option<String>,
    pub country: Option<String>,
    pub country_code: Option<String>,
    /// The nearest town's time zone, however far it is.
    pub zone: String,
    pub km: f64,
}

/// Great-circle distance in km.
pub fn distance_km(a: (f64, f64), b: (f64, f64)) -> f64 {
    let (la1, la2) = (a.0.to_radians(), b.0.to_radians());
    let dla = (b.0 - a.0).to_radians();
    let dlo = (b.1 - a.1).to_radians();
    let h = (dla / 2.0).sin().powi(2) + la1.cos() * la2.cos() * (dlo / 2.0).sin().powi(2);
    2.0 * EARTH_KM * h.sqrt().min(1.0).asin()
}

pub fn gazetteer() -> &'static Gazetteer {
    static G: OnceLock<Gazetteer> = OnceLock::new();
    G.get_or_init(|| {
        let mut text = String::new();
        GzDecoder::new(TABLE)
            .read_to_string(&mut text)
            .expect("the built-in place table unpacks");
        parse(&text).expect("the built-in place table reads")
    })
}

fn parse(text: &str) -> Option<Gazetteer> {
    let mut g = Gazetteer {
        countries: Vec::new(),
        regions: Vec::new(),
        zones: Vec::new(),
        towns: Vec::new(),
    };
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        match f.as_slice() {
            ["C", code, name] => g.countries.push((code.to_string(), name.to_string())),
            ["R", country, code, name] => g.regions.push(Region {
                country_code: country.to_string(),
                code: code.to_string(),
                name: name.to_string(),
            }),
            ["Z", name] => g.zones.push(name.to_string()),
            ["T", name, lat, lon, country, region, zone] => g.towns.push(Town {
                name: name.to_string(),
                lat: lat.parse().ok()?,
                lon: lon.parse().ok()?,
                country_code: country.to_string(),
                region: region.parse().ok(),
                zone: zone.parse().ok()?,
            }),
            _ => return None,
        }
    }
    Some(g)
}

impl Gazetteer {
    pub fn region_of(&self, town: &Town) -> Option<&Region> {
        self.regions.get(town.region?)
    }

    pub fn country_name(&self, code: &str) -> Option<&str> {
        self.countries
            .iter()
            .find(|(c, _)| c == code)
            .map(|(_, name)| name.as_str())
    }

    /// The nearest town and its distance. Towns are ordered by latitude, so
    /// the search walks north and south from the position and stops once
    /// latitude alone is farther than the best found.
    pub fn nearest<'a>(&'a self, lat: f64, lon: f64) -> Option<(&'a Town, f64)> {
        let (south, north) = self
            .towns
            .split_at(self.towns.partition_point(|t| t.lat < lat));
        let mut best: Option<(&Town, f64)> = None;
        let mut walk = |towns: &mut dyn Iterator<Item = &'a Town>| {
            for t in towns {
                let by_latitude = (t.lat - lat).abs().to_radians() * EARTH_KM;
                if best.is_some_and(|(_, km)| by_latitude > km) {
                    break;
                }
                let km = distance_km((lat, lon), (t.lat, t.lon));
                if best.is_none_or(|(_, b)| km < b) {
                    best = Some((t, km));
                }
            }
        };
        walk(&mut north.iter());
        walk(&mut south.iter().rev());
        best
    }

    pub fn name(&self, lat: f64, lon: f64) -> Option<Named> {
        let (town, km) = self.nearest(lat, lon)?;
        let near = km <= NAMED_WITHIN_KM;
        let named = |s: Option<&str>| s.filter(|_| near).map(str::to_string);
        Some(Named {
            place: named(Some(&town.name)),
            region: named(self.region_of(town).map(|r| r.name.as_str())),
            country: named(self.country_name(&town.country_code)),
            country_code: named(Some(&town.country_code)),
            zone: self.zones[town.zone].clone(),
            km,
        })
    }
}

/// What a place name typed by a person stands for.
#[derive(Debug, PartialEq)]
pub enum Meant {
    /// Towns of that name: their positions.
    Towns(Vec<(f64, f64)>),
    Region {
        country_code: String,
        name: String,
    },
    Country {
        country_code: String,
    },
}

/// Names compare without case, accents and punctuation, and with the usual
/// short forms written out.
fn plain(name: &str) -> String {
    let ascii = deunicode::deunicode(name).to_lowercase();
    let words = ascii
        .split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|w| !w.is_empty())
        .map(|w| match w {
            "st" => "saint",
            "ste" => "sainte",
            "ft" => "fort",
            "mt" => "mount",
            w => w,
        });
    words.collect::<Vec<_>>().join(" ")
}

impl Gazetteer {
    /// `Springfield`, `Springfield, Illinois`, `Springfield, US`, `Bavaria`
    /// or `Japan`. A country or region wins over a town of the same name.
    pub fn look_up(&self, typed: &str) -> Option<Meant> {
        let mut parts = typed.split(',').map(plain).filter(|p| !p.is_empty());
        let name = parts.next()?;
        let within: Vec<String> = parts.collect();
        let country_is = |code: &str, name: &str| {
            plain(code) == name || self.country_name(code).is_some_and(|c| plain(c) == name)
        };
        let region_is = |r: &Region, name: &str| plain(&r.name) == name || plain(&r.code) == name;
        if within.is_empty() {
            let country = self.countries.iter().find(|(_, n)| plain(n) == name);
            if let Some((code, _)) = country {
                return Some(Meant::Country {
                    country_code: code.clone(),
                });
            }
        }
        let region = self.regions.iter().find(|r| {
            plain(&r.name) == name && within.iter().all(|w| country_is(&r.country_code, w))
        });
        if let Some(r) = region {
            return Some(Meant::Region {
                country_code: r.country_code.clone(),
                name: r.name.clone(),
            });
        }
        let towns: Vec<(f64, f64)> = self
            .towns
            .iter()
            .filter(|t| {
                plain(&t.name) == name
                    && within.iter().all(|w| {
                        country_is(&t.country_code, w)
                            || self.region_of(t).is_some_and(|r| region_is(r, w))
                    })
            })
            .map(|t| (t.lat, t.lon))
            .collect();
        (!towns.is_empty()).then_some(Meant::Towns(towns))
    }

    /// Town names that hold the typed one, for a message.
    pub fn like(&self, typed: &str) -> Vec<String> {
        let typed = plain(typed.split(',').next().unwrap_or(typed));
        let mut names: Vec<String> = self
            .towns
            .iter()
            .filter(|t| !typed.is_empty() && plain(&t.name).contains(&typed))
            .map(|t| t.name.clone())
            .collect();
        names.sort_by_key(|n| (n.len(), n.clone()));
        names.dedup();
        names.truncate(5);
        names
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_places() {
        let g = gazetteer();
        let towns = |typed: &str| match g.look_up(typed) {
            Some(Meant::Towns(t)) => t.len(),
            other => panic!("{typed}: {other:?}"),
        };
        assert!(towns("London") > towns("london, canada"));
        assert_eq!(towns("St. Louis, MO"), 1);
        assert_eq!(towns("saint louis, Missouri, United States"), 1);
        assert!(towns("reykjavik") == 1);
        assert_eq!(
            g.look_up("japan"),
            Some(Meant::Country {
                country_code: "JP".into()
            })
        );
        assert!(matches!(g.look_up("Bavaria"), Some(Meant::Region { .. })));
        assert_eq!(g.look_up("Nosuchplace"), None);
        assert_eq!(g.look_up(", ,"), None);
        assert!(!g.like("reykj").is_empty());
    }

    #[test]
    fn a_position_in_town_gets_its_names_and_zone() {
        let n = gazetteer().name(64.1466, -21.9426).unwrap();
        assert_eq!(n.place.as_deref(), Some("Reykjavík"));
        assert_eq!(n.country.as_deref(), Some("Iceland"));
        assert_eq!(n.zone, "Atlantic/Reykjavik");
        assert!(n.km < 5.0, "{}", n.km);
    }

    #[test]
    fn open_sea_has_a_zone_and_no_town() {
        let n = gazetteer().name(-48.0, -123.0).unwrap();
        assert_eq!(n.place, None);
        assert_eq!(n.country, None);
        assert!(!n.zone.is_empty());
    }

    #[test]
    fn the_walk_by_latitude_finds_what_a_full_search_finds() {
        let g = gazetteer();
        // Both sides of the date line, a pole, the equator, dense and empty.
        for at in [
            (-16.8, 179.99),
            (-16.8, -179.99),
            (89.9, 10.0),
            (0.0, 0.0),
            (51.5, -0.1),
            (-54.0, -36.0),
        ] {
            let full = g
                .towns
                .iter()
                .map(|t| distance_km(at, (t.lat, t.lon)))
                .fold(f64::INFINITY, f64::min);
            assert_eq!(g.nearest(at.0, at.1).unwrap().1, full, "{at:?}");
        }
    }
}
