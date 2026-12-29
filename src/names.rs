//! Agent-name validation, comparison keys and generated colour-animal-digit names.

const COLOURS: [&str; 16] = [
    "red", "green", "blue", "gold", "gray", "pink", "teal", "amber", "black", "white", "coral",
    "olive", "navy", "rose", "jade", "plum",
];

const ANIMALS: [&str; 24] = [
    "fox", "dog", "cat", "owl", "bee", "ant", "bat", "elk", "cod", "hen", "yak", "emu", "wolf",
    "hawk", "lynx", "crow", "seal", "deer", "frog", "hare", "mole", "swan", "toad", "wren",
];

fn letter(c: u8) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_uppercase()
}

/// Reports whether name satisfies the agent-name rule and is not reserved.
///
/// The accepted shape is `^[A-Za-z][A-Za-z0-9_-]{1,23}$`. The reserved names are
/// `room`, `all`, `system` and `irc`, compared without ASCII case.
pub(crate) fn valid(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.len() < 2 || bytes.len() > 24 || !letter(bytes[0]) {
        return false;
    }
    if !bytes[1..]
        .iter()
        .all(|&c| letter(c) || c.is_ascii_digit() || c == b'_' || c == b'-')
    {
        return false;
    }
    !matches!(key(name).as_str(), "room" | "all" | "system" | "irc")
}

/// Returns the exact agent-visible error for an invalid name, or nothing.
pub(crate) fn check(name: &str) -> Result<(), String> {
    if valid(name) {
        Ok(())
    } else {
        Err("bad name: use letters, 0-9, _ or -, 2-24 chars, letter first".into())
    }
}

/// Returns the ASCII-lowercase form used whenever agent names are compared.
///
/// The display spelling is owned by the first stored agent row; this key never
/// changes the spelling callers see.
pub(crate) fn key(name: &str) -> String {
    name.to_ascii_lowercase()
}

/// Generates a free colour-animal-digit name using caller-supplied randomness.
///
/// `rnd(n)` must return a number in `[0, n)`. `taken` is consulted for every
/// candidate. The first twenty attempts use one digit, the next twenty two
/// digits, and the rest three digits; after 1000 collisions the error is
/// `no free name`. Errors from `taken` are returned unchanged.
pub(crate) fn generate<Rnd, Taken>(rnd: &mut Rnd, taken: &mut Taken) -> Result<String, String>
where
    Rnd: FnMut(usize) -> usize,
    Taken: FnMut(&str) -> Result<bool, String>,
{
    for attempt in 0..1000 {
        let mut name = String::from(COLOURS[rnd(COLOURS.len())]);
        name.push_str(ANIMALS[rnd(ANIMALS.len())]);
        let n = if attempt < 20 {
            rnd(9) + 1
        } else if attempt < 40 {
            rnd(90) + 10
        } else {
            rnd(900) + 100
        };
        name.push_str(&n.to_string());
        if !taken(&name)? {
            return Ok(name);
        }
    }
    Err("no free name".into())
}

#[cfg(test)]
mod tests {
    use super::{check, generate, key, valid};
    use rand::{Rng, SeedableRng, rngs::StdRng};

    #[test]
    fn valid_names_match_go_table() {
        for (name, want) in [
            ("ab", true),
            ("greenfox1", true),
            ("a_b-c9", true),
            ("a-", true),
            ("irc1", true),
            ("roomy", true),
            (&"a".repeat(24), true),
            ("Bob", true),
            ("BoldLeopard", true),
            ("a-B_9", true),
            ("Abc", true),
            ("", false),
            ("a", false),
            (&"a".repeat(25), false),
            ("9ab", false),
            ("B", false),
            ("1abc", false),
            ("-abc", false),
            ("_abc", false),
            ("a b", false),
            ("a.b", false),
            ("room", false),
            ("all", false),
            ("system", false),
            ("irc", false),
            ("ROOM", false),
            ("Irc", false),
        ] {
            assert_eq!(valid(name), want, "{name}");
        }
    }

    #[test]
    fn check_returns_exact_invalid_error() {
        assert_eq!(check("greenfox1"), Ok(()));
        for name in ["", "a", "Room", "room", "a b"] {
            assert_eq!(
                check(name),
                Err("bad name: use letters, 0-9, _ or -, 2-24 chars, letter first".into())
            );
        }
    }

    #[test]
    fn key_lowercases_ascii() {
        for (input, want) in [
            ("GreenFox1", "greenfox1"),
            ("BLUEdOg7", "bluedog7"),
            ("already-fine_2", "already-fine_2"),
            ("", ""),
        ] {
            assert_eq!(key(input), want);
        }
    }

    fn scripted(values: &[usize]) -> impl FnMut(usize) -> usize + '_ {
        let mut index = 0;
        move |_| {
            if index < values.len() {
                let value = values[index];
                index += 1;
                value
            } else {
                0
            }
        }
    }

    #[test]
    fn generate_scripted_name() {
        let mut rnd = scripted(&[1, 0, 0]);
        let mut free = |_: &str| Ok(false);
        assert_eq!(generate(&mut rnd, &mut free).unwrap(), "greenfox1");
    }

    #[test]
    fn generate_widens_after_collision_thresholds() {
        let mut zero = |_| 0;
        let mut calls = 0;
        let mut taken = |_: &str| {
            calls += 1;
            Ok(calls <= 20)
        };
        assert_eq!(generate(&mut zero, &mut taken).unwrap(), "redfox10");
        assert_eq!(calls, 21);

        let mut zero = |_| 0;
        let mut calls = 0;
        let mut taken = |_: &str| {
            calls += 1;
            Ok(calls <= 40)
        };
        assert_eq!(generate(&mut zero, &mut taken).unwrap(), "redfox100");
        assert_eq!(calls, 41);
    }

    #[test]
    fn generate_stops_after_one_thousand_collisions() {
        let mut zero = |_| 0;
        let mut calls = 0;
        let mut taken = |_: &str| {
            calls += 1;
            Ok(true)
        };
        assert_eq!(generate(&mut zero, &mut taken), Err("no free name".into()));
        assert_eq!(calls, 1000);
    }

    #[test]
    fn generate_returns_taken_error_unchanged() {
        let mut zero = |_| 0;
        let mut taken = |_: &str| Err("boom".to_string());
        assert_eq!(generate(&mut zero, &mut taken), Err("boom".into()));
    }

    #[test]
    fn generated_names_are_valid() {
        let mut rng = StdRng::seed_from_u64(1);
        let mut rnd = |n| rng.gen_range(0..n);
        let mut free = |_: &str| Ok(false);
        for _ in 0..10_000 {
            assert!(valid(&generate(&mut rnd, &mut free).unwrap()));
        }
    }
}
