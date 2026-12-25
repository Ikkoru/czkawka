use super::*;

const SECONDS: usize = 8;

// Numbers that look random, but are the same in every run
fn noise(seed: u32, volume: f64) -> Vec<f64> {
    let mut state = seed;
    let mut last = 0.0;
    (0..SECONDS * SAMPLE_RATE)
        .map(|_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            last = 0.5 * last + (f64::from(state >> 16) / 65536.0 - 0.5) * volume;
            last
        })
        .collect()
}

fn mix(first: &[f64], second: &[f64]) -> Vec<i16> {
    first.iter().zip(second).map(|(a, b)| (a + b) as i16).collect()
}

fn sound(seed: u32) -> Vec<i16> {
    noise(seed, 10_000.0).iter().map(|sample| *sample as i16).collect()
}

fn is_same(first: &[i16], second: &[i16]) -> bool {
    matches!(compare(first, second), Similarity::Same(_))
}

#[test]
fn changes_made_by_encoding_are_ignored() {
    let original = noise(1, 10_000.0);
    let encoded = mix(&original, &noise(2, 2_000.0));
    assert!(is_same(&sound(1), &encoded));
    let quieter = encoded.iter().map(|sample| sample / -5).collect::<Vec<_>>();
    assert!(is_same(&sound(1), &quieter), "volume and polarity");
    for shift in [1, 117, 1000] {
        assert_eq!(find_shift(&encoded, &encoded[shift..], MAX_CODEC_SHIFT), shift as isize);
        assert!(is_same(&sound(1), &encoded[shift..]) && is_same(&encoded[shift..], &sound(1)));
    }
}

#[test]
fn partly_different_sound_is_found() {
    let music = noise(1, 10_000.0);
    let speech = |seed, from: usize, to: usize| {
        let mut speech = noise(seed, 10_000.0);
        speech[..from * WINDOW].fill(0.0);
        speech[to * WINDOW..].fill(0.0);
        mix(&music, &speech)
    };
    assert_eq!(
        compare(&speech(2, 3, 4), &speech(3, 3, 4)),
        Similarity::Partly,
        "one word"
    );
    assert_eq!(
        compare(&speech(2, 0, 16), &speech(3, 0, 16)),
        Similarity::Partly,
        "everywhere"
    );
    assert_eq!(compare(&sound(1), &speech(3, 3, 4)), Similarity::Partly, "added");
    assert_eq!(compare(&sound(1), &sound(1)[..10 * WINDOW]), Similarity::Partly, "cut");
    let shifted = &sound(1)[MAX_CODEC_SHIFT * 2..];
    assert_eq!(compare(&sound(1), shifted), Similarity::Partly, "shifted");
}

#[test]
fn unrelated_sound_is_different() {
    assert_eq!(compare(&sound(1), &sound(2)), Similarity::Different);
    let silence = vec![3; SECONDS * SAMPLE_RATE];
    assert_eq!(compare(&silence, &sound(1)), Similarity::Different);
    assert_eq!(compare(&sound(1), &[]), Similarity::Different);
    assert!(is_same(&silence, &[]) && is_same(&[], &[]));
}

#[test]
fn only_missing_levels_are_lost() {
    let full = [-20.0, -30.0, -36.0, -46.0, -58.0, -77.0];
    assert!(!has_lost_levels(&full, &full));
    assert!(!has_lost_levels(&full.map(|level| level - 15.0), &full), "volume");
    assert!(has_lost_levels(&[-20.0, -30.0, -36.0, -46.0, -70.0, -110.0], &full));
    assert!(
        has_lost_levels(&[-20.0, -120.0, -36.0, -46.0, -58.0, -77.0], &full),
        "mono"
    );
    let quiet_end = [-20.0, -30.0, -36.0, -46.0, -58.0, -90.0];
    let cut_end = [-20.0, -30.0, -36.0, -46.0, -58.0, -120.0];
    assert!(!has_lost_levels(&cut_end, &quiet_end), "only noise is missing");
}
