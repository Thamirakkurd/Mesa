//! How smoothly an app moves. Android counts the time between two pictures of every app for
//! itself, so Mesa reads its numbers twice and takes the difference. They are left as they are
//! while there is room for the app: Android needs them, too.

use std::collections::BTreeMap;

/// Seconds that are measured when nothing else is asked for, and at most.
pub const SECONDS: u32 = 10;
pub const MOST_SECONDS: u32 = 60;
/// Read the numbers. Where they are not counted yet, this also begins it.
pub const COMMAND: &str = "dumpsys SurfaceFlinger --timestats -dump -enable; \
    dumpsys thermalservice | grep -m1 'Thermal Status'";
/// Android has room for so many parts of the screen, and each window that opens is a new one.
/// After some days with the phone on, no new window is counted any more.
const ROOM: usize = 200;
/// Begin the numbers again.
pub const BEGIN_AGAIN: &str = "dumpsys SurfaceFlinger --timestats -clear -enable";
/// From this many milliseconds on, somebody sees that a picture came late.
const LATE: u32 = 34;
/// This long, the picture stands still.
const STILL: u32 = 100;
/// An app that draws nothing for so long has nothing new to show. That is no fault.
const CALM: u32 = 500;

/// How often each time between two pictures came, in milliseconds.
type Times = BTreeMap<u32, u32>;

/// What was counted for one part of the screen, such as the picture of a game.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Layer {
    rate: u32,
    times: Times,
    dropped: u32,
}

/// Those of one app, by name.
fn layers(dump: &str, package: &str) -> BTreeMap<String, Layer> {
    let mut found: BTreeMap<String, Layer> = BTreeMap::new();
    let mut rate = 0;
    let mut now: Option<(String, Layer)> = None;
    let mut wants_times = false;
    let mut keep = |done: Option<(String, Layer)>| {
        let Some((name, layer)) = done else { return };
        // The same one is told again for each speed of the screen.
        let sum = found.entry(name).or_default();
        sum.rate = sum.rate.max(layer.rate);
        sum.dropped += layer.dropped;
        for (time, count) in layer.times {
            *sum.times.entry(time).or_default() += count;
        }
    };
    for line in dump.lines() {
        if std::mem::take(&mut wants_times) {
            if let Some((_, layer)) = &mut now {
                layer.times = times(line);
            }
            continue;
        }
        let Some((key, value)) = line.split_once(" = ") else {
            wants_times = line.starts_with("present2present histogram");
            continue;
        };
        match key {
            "displayRefreshRate" => {
                keep(now.take());
                rate = value.trim_end_matches(" fps").parse().unwrap_or(0);
            }
            "layerName" if belongs(value, package) => {
                let layer = Layer {
                    rate,
                    ..Layer::default()
                };
                now = Some((value.to_owned(), layer));
            }
            "droppedFrames" => {
                if let Some((_, layer)) = &mut now {
                    layer.dropped = value.parse().unwrap_or(0);
                }
            }
            _ => {}
        }
    }
    keep(now);
    found
}

/// Whether Android may not count this app: it has no numbers of it, or no room for a new window.
/// An app can have an old window among them that says nothing about the one in front.
pub fn has_no_room(dump: &str, package: &str) -> bool {
    parts(dump) >= ROOM || layers(dump, package).is_empty()
}

/// How many parts of the screen Android has numbers of.
fn parts(dump: &str) -> usize {
    dump.matches("layerName = ").count()
}

/// Whether "SurfaceView[com.example.game/com.example.game.Main]#12" is of this app.
fn belongs(layer: &str, package: &str) -> bool {
    let is_part = |c: char| c.is_ascii_alphanumeric() || c == '.' || c == '_';
    layer.split(|c| !is_part(c)).any(|word| word == package)
}

/// "0ms=0 1ms=4 …"
fn times(line: &str) -> Times {
    let one = |pair: &str| {
        let (time, count) = pair.split_once("ms=")?;
        Some((time.parse().ok()?, count.parse().ok()?))
    };
    let all = line.split_whitespace().filter_map(one);
    all.filter(|(_, count)| *count != 0).collect()
}

fn count(times: &Times) -> u32 {
    times.values().sum()
}

/// What came after `before`. Android starts again from nothing now and then.
fn since(before: Option<&Layer>, after: &Layer) -> Layer {
    let Some(before) = before.filter(|before| {
        let had = |(time, count): (&u32, &u32)| after.times.get(time).unwrap_or(&0) >= count;
        before.times.iter().all(had)
    }) else {
        return after.clone();
    };
    let mut times = after.times.clone();
    for (time, count) in &before.times {
        if let Some(now) = times.get_mut(time) {
            *now -= count;
        }
    }
    times.retain(|_, count| *count != 0);
    Layer {
        rate: after.rate,
        times,
        dropped: after.dropped.saturating_sub(before.dropped),
    }
}

/// Tell what happened between the two readings.
pub fn report(before: &str, after: &str, package: &str) -> Result<String, String> {
    let old = layers(before, package);
    let moved = layers(after, package)
        .iter()
        .map(|(name, layer)| since(old.get(name), layer))
        // The one with most pictures is what the user looks at.
        .max_by_key(|layer| count(&layer.times))
        .filter(|layer| count(&layer.times) > 1);
    let Some(layer) = moved else {
        return Err(format!(
            "Android counted no new picture of {package} (it has numbers of {} parts of the \
             screen). Open it, bring it to the front, and measure while something moves. If \
             something did move, measure once more: the numbers were begun again.",
            parts(after)
        ));
    };
    let moving: Times = layer
        .times
        .iter()
        .filter(|(time, _)| **time < CALM)
        .map(|(time, count)| (*time, *count))
        .collect();
    let all = count(&moving).max(1);
    let took: u32 = moving.iter().map(|(time, count)| time * count).sum();
    let from = |limit: u32| moving.range(limit..).map(|(_, count)| count).sum::<u32>();
    let (late, still) = (from(LATE), from(STILL));
    let speed = f64::from(all) * 1000.0 / f64::from(took.max(1));
    let share = f64::from(late) * 100.0 / f64::from(all);
    let mut text = format!(
        "{speed:.0} pictures a second while it moved ({all} pictures; the screen can show {})\n\
         {late} came late (after {LATE} ms or more): {share:.1} %\n",
        layer.rate
    );
    match moving.keys().next_back().filter(|_| still > 0) {
        Some(longest) => text.push_str(&format!(
            "{still} times it stood still for {STILL} ms or more, the longest about {longest} ms\n"
        )),
        None => text.push_str("it never stood still\n"),
    }
    if let Some(heat) = heat(after) {
        text.push_str(&format!("the phone is {heat}\n"));
    }
    let verdict = if speed < 50.0 || share >= 5.0 {
        "NOT SMOOTH: the user sees it. Make it lighter: fewer triangles, lights, shadows, big \
         pictures and scripts that run for each picture. Then measure again."
    } else if share >= 1.0 || still > 0 {
        "ALMOST SMOOTH: short hitches. They often come from loading something while it runs."
    } else {
        "SMOOTH."
    };
    text.push_str(verdict);
    Ok(text)
}

/// A hot phone slows down by itself.
fn heat(dump: &str) -> Option<&'static str> {
    let (_, level) = dump.split_once("Thermal Status:")?;
    match level.split_whitespace().next()? {
        "0" => None,
        "1" | "2" => Some("getting warm"),
        _ => Some("hot, and slows down by itself: let it cool, and measure again"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GAME: &str = "com.example.akre";

    /// As Android 17 writes it, with fewer lines.
    fn dump(name: &str, times: &str, dropped: u32) -> String {
        format!(
            "SurfaceFlinger TimeStats:\nLegacy stats are as follows:\ntotalFrames = 9000\n\
             presentToPresent histogram is as below:\n0ms=1 8ms=7000 \n\n\
             Global aggregated jank payload (Timeline stats):\ndisplayRefreshRate = 120 fps\n\
             renderRate = 120 fps\ntotalTimelineFrames = 1\n\n\
             displayRefreshRate = 120 fps\nrenderRate = 60 fps\nuid = 10240\n\
             layerName = {name}\npackageName = \ngameMode = Standard\ntotalFrames = 600\n\
             droppedFrames = {dropped}\nJank payload for this layer:\njankyFrames = 0\n\
             averageFPS = 58.000\npost2present histogram is as below:\n5ms=600 \n\
             present2present histogram is as below:\n{times} \n\n\
             displayRefreshRate = 120 fps\nlayerName = StatusBar#77\n\
             present2present histogram is as below:\n8ms=9999 \nThermal Status: 0\n"
        )
    }

    fn game(times: &str) -> String {
        dump(
            &format!("SurfaceView[{GAME}/com.godot.game.GodotApp](BLAST)#112"),
            times,
            0,
        )
    }

    #[test]
    fn a_smooth_game() {
        let told = report(&game("16ms=100"), &game("16ms=500 17ms=200 1000ms=1"), GAME).unwrap();
        assert!(
            told.starts_with("61 pictures a second while it moved (600 pictures;"),
            "{told}"
        );
        assert!(told.contains("the screen can show 120"), "{told}");
        assert!(
            told.contains("0 came late") && told.ends_with("SMOOTH."),
            "{told}"
        );
        assert!(!told.contains("NOT") && !told.contains("ALMOST"), "{told}");
        assert!(told.contains("it never stood still"), "{told}");
    }

    #[test]
    fn a_heavy_game() {
        let told = report("", &game("16ms=100 33ms=20 50ms=100 250ms=2"), GAME).unwrap();
        assert!(told.contains("102 came late"), "{told}");
        assert!(told.contains("2 times it stood still"), "{told}");
        assert!(told.contains("the longest about 250 ms"), "{told}");
        assert!(told.contains("NOT SMOOTH"), "{told}");
        let hitch = report("", &game("16ms=900 150ms=1"), GAME).unwrap();
        assert!(hitch.contains("ALMOST SMOOTH"), "{hitch}");
    }

    #[test]
    fn android_may_start_from_nothing_in_between() {
        let told = report(&game("16ms=5000"), &game("16ms=300"), GAME).unwrap();
        assert!(told.contains("(300 pictures;"), "{told}");
    }

    #[test]
    fn an_app_that_shows_nothing_new_is_told_apart() {
        let same = game("16ms=100");
        assert!(report(&same, &same, GAME)
            .unwrap_err()
            .contains("no new picture"));
        let other = report("", &game("16ms=9"), "com.example").unwrap_err();
        assert!(
            other.contains("no new picture of com.example (it has numbers of 2"),
            "{other}"
        );
        assert!(belongs("com.example.akre/com.example.akre.Main#3", GAME));
        assert!(!belongs("com.example.akre2/.Main#3", GAME));
    }

    #[test]
    fn a_full_list_has_no_room_for_a_new_window() {
        let one = game("16ms=9");
        assert!(!has_no_room(&one, GAME));
        assert!(has_no_room(&one, "com.example"));
        assert!(has_no_room("", GAME));
        // An old window of the app is in it, but the one in front is not.
        let full = one.clone() + &"layerName = Toast#1\n".repeat(ROOM);
        assert!(has_no_room(&full, GAME));
    }

    #[test]
    fn a_hot_phone_is_told() {
        assert_eq!(heat("Thermal Status: 0"), None);
        assert_eq!(heat("x\nThermal Status: 2\n"), Some("getting warm"));
        assert!(heat("Thermal Status: 4").unwrap().starts_with("hot"));
        assert_eq!(heat(""), None);
    }
}
