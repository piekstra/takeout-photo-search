//! Places without a network: the GeoNames towns of over 1,000 inhabitants,
//! built into the binary (`scripts/build_gazetteer.py`).

use std::io::Read;
use std::sync::OnceLock;

use flate2::read::GzDecoder;

static TABLE: &[u8] = include_bytes!("../assets/places.tsv.gz");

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

#[derive(Debug)]
pub struct Gazetteer {
    pub countries: Vec<(String, String)>,
    pub regions: Vec<String>,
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
            ["R", _, _, name] => g.regions.push(name.to_string()),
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
    pub fn region_of(&self, town: &Town) -> Option<&str> {
        self.regions.get(town.region?).map(String::as_str)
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
            region: named(self.region_of(town)),
            country: named(self.country_name(&town.country_code)),
            country_code: named(Some(&town.country_code)),
            zone: self.zones[town.zone].clone(),
            km,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
