//! When something was taken: the instant, the local time, and how each is
//! known.

use jiff::civil::DateTime;
use jiff::tz::{Offset, TimeZone};
use jiff::Timestamp;

use crate::names::NameTime;

/// Everything known about one item's time, before it is weighed.
#[derive(Debug, Clone, Default)]
pub struct Clues {
    /// Google's `photoTakenTime`, seconds since 1970.
    pub google: Option<i64>,
    /// The camera's own clock, and its offset from UTC in minutes if it wrote
    /// one.
    pub camera: Option<(DateTime, Option<i32>)>,
    pub name: Option<NameTime>,
    /// The zone of the place it was taken.
    pub place_zone: Option<String>,
    pub home_zone: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Taken {
    pub utc: Option<i64>,
    pub local: Option<DateTime>,
    pub offset_minutes: Option<i32>,
    pub zone: Option<String>,
    pub time_source: Option<&'static str>,
    pub zone_source: Option<&'static str>,
}

/// The widest offset in use is UTC+14.
const WIDEST: i64 = 14 * 60;

pub fn weigh(c: &Clues) -> Taken {
    if let Some(utc) = c.google {
        let mut t = Taken {
            utc: Some(utc),
            time_source: Some("google"),
            ..Taken::default()
        };
        place_instant(&mut t, c);
        return t;
    }
    if let Some((local, offset)) = c.camera {
        return from_local(local, offset, "camera", c);
    }
    match c.name {
        Some(n) if n.utc => {
            let mut t = Taken {
                utc: utc_seconds(n.at),
                time_source: Some("name"),
                ..Taken::default()
            };
            place_instant(&mut t, c);
            t
        }
        Some(n) if n.day_only => Taken {
            local: Some(n.at),
            time_source: Some("name-day"),
            ..Taken::default()
        },
        Some(n) => from_local(n.at, None, "name", c),
        None => Taken::default(),
    }
}

/// Find the local time of a known instant.
fn place_instant(t: &mut Taken, c: &Clues) {
    let Some(utc) = t.utc else { return };
    if in_zone(t, utc, &c.place_zone, "place") {
        return;
    }
    let camera = c.camera.and_then(|(local, offset)| {
        offset
            .or_else(|| offset_between(local, utc))
            .map(|m| (m, "camera"))
    });
    let name = c
        .name
        .filter(|n| !n.utc && !n.day_only)
        .and_then(|n| offset_between(n.at, utc))
        .map(|m| (m, "name"));
    if let Some((minutes, source)) = camera.or(name) {
        t.offset_minutes = Some(minutes);
        t.local = local_at(utc, minutes);
        t.zone_source = Some(source);
        return;
    }
    in_zone(t, utc, &c.home_zone, "home");
}

fn in_zone(t: &mut Taken, utc: i64, zone: &Option<String>, source: &'static str) -> bool {
    let found = zone.as_ref().and_then(|name| {
        let tz = TimeZone::get(name).ok()?;
        let at = Timestamp::from_second(utc).ok()?.to_zoned_datetime(tz);
        Some((name, at))
    });
    let Some((name, at)) = found else {
        return false;
    };
    t.local = Some(at.datetime());
    t.offset_minutes = Some(at.offset().seconds() / 60);
    t.zone = Some(name.clone());
    t.zone_source = Some(source);
    true
}

/// A local time whose instant is not known from elsewhere.
fn from_local(local: DateTime, offset: Option<i32>, time_source: &'static str, c: &Clues) -> Taken {
    let mut t = Taken {
        local: Some(local),
        time_source: Some(time_source),
        ..Taken::default()
    };
    if let Some(minutes) = offset {
        t.offset_minutes = Some(minutes);
        t.utc = utc_seconds(local).map(|s| s - i64::from(minutes) * 60);
        t.zone_source = Some("camera");
        return t;
    }
    for (zone, source) in [(&c.place_zone, "place"), (&c.home_zone, "home")] {
        let at = zone
            .as_ref()
            .and_then(|z| local.in_tz(z).ok().map(|at| (z, at)));
        if let Some((zone, at)) = at {
            t.utc = Some(at.timestamp().as_second());
            t.offset_minutes = Some(at.offset().seconds() / 60);
            t.zone = Some(zone.clone());
            t.zone_source = Some(source);
            break;
        }
    }
    t
}

fn utc_seconds(at: DateTime) -> Option<i64> {
    Some(
        at.to_zoned_datetime(TimeZone::UTC)
            .ok()?
            .timestamp()
            .as_second(),
    )
}

fn local_at(utc: i64, minutes: i32) -> Option<DateTime> {
    let offset = Offset::from_seconds(minutes * 60).ok()?;
    Some(offset.to_datetime(Timestamp::from_second(utc).ok()?))
}

/// The offset a local clock was at, when the two describe one moment: a
/// quarter of an hour, as all offsets are, give or take a slow clock.
fn offset_between(local: DateTime, utc: i64) -> Option<i32> {
    const SLACK_SECONDS: i64 = 120;
    let apart = utc_seconds(local)? - utc;
    let quarters = (apart as f64 / 900.0).round() as i64;
    let close = (apart - quarters * 900).abs() <= SLACK_SECONDS;
    (close && (quarters * 15).abs() <= WIDEST).then_some((quarters * 15) as i32)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::names;

    const NOON_UTC: i64 = 1_612_353_600; // 2021-02-03T12:00:00Z

    fn local(t: &Taken) -> String {
        t.local.map(|l| l.to_string()).unwrap_or_default()
    }

    #[test]
    fn the_place_decides_the_zone() {
        let t = weigh(&Clues {
            google: Some(NOON_UTC),
            place_zone: Some("Asia/Tokyo".into()),
            home_zone: Some("Europe/Paris".into()),
            ..Clues::default()
        });
        assert_eq!(local(&t), "2021-02-03T21:00:00");
        assert_eq!(t.zone_source, Some("place"));
        assert_eq!(t.offset_minutes, Some(540));
    }

    #[test]
    fn a_local_time_in_the_name_gives_the_offset() {
        let t = weigh(&Clues {
            google: Some(NOON_UTC),
            name: names::time("IMG_20210203_173003.jpg"),
            home_zone: Some("Europe/Paris".into()),
            ..Clues::default()
        });
        assert_eq!(local(&t), "2021-02-03T17:30:00");
        assert_eq!((t.offset_minutes, t.zone_source), (Some(330), Some("name")));
    }

    #[test]
    fn a_name_from_another_moment_gives_none() {
        let t = weigh(&Clues {
            google: Some(NOON_UTC),
            name: names::time("IMG_20190203_173003.jpg"),
            home_zone: Some("Europe/Paris".into()),
            ..Clues::default()
        });
        assert_eq!((t.offset_minutes, t.zone_source), (Some(60), Some("home")));
    }

    #[test]
    fn with_no_zone_at_all_only_the_instant_is_known() {
        let t = weigh(&Clues {
            google: Some(NOON_UTC),
            name: names::time("PXL_20210203_120000000.jpg"),
            ..Clues::default()
        });
        assert_eq!(
            (t.utc, t.local, t.zone_source),
            (Some(NOON_UTC), None, None)
        );
    }

    #[test]
    fn a_camera_without_a_sidecar() {
        let at = "2021-07-03T12:00:00".parse().unwrap();
        let mut c = Clues {
            camera: Some((at, Some(-240))),
            ..Clues::default()
        };
        let t = weigh(&c);
        assert_eq!(t.utc, Some(1_625_328_000));
        c.camera = Some((at, None));
        c.home_zone = Some("America/New_York".into());
        assert_eq!(weigh(&c).utc, t.utc);
        c.home_zone = None;
        assert_eq!((weigh(&c).utc, weigh(&c).local), (None, Some(at)));
    }
}
