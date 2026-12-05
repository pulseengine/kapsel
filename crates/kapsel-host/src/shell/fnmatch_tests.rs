//! The iterative matcher: no recursion on long input, bounded time on
//! patterns with many `*`, and the same answers as the recursive matcher it
//! replaced on every small all-active pattern (pathname expansion's case).

use super::{class_match, fnmatch};

fn active(p: &str) -> Vec<(char, bool)> {
    p.chars().map(|c| (c, true)).collect()
}

fn chars(s: &str) -> Vec<char> {
    s.chars().collect()
}

/// The recursive matcher of v0.3, kept as the oracle for all-active patterns.
fn old(p: &[(char, bool)], s: &[char]) -> bool {
    match p.first() {
        None => s.is_empty(),
        Some(&('*', true)) => (0..=s.len()).any(|i| old(&p[1..], &s[i..])),
        Some(&('?', true)) => !s.is_empty() && old(&p[1..], &s[1..]),
        Some(&('[', true)) => {
            if s.is_empty() {
                return false;
            }
            let mut i = 1;
            let neg = matches!(p.get(i), Some(&('!', _)) | Some(&('^', _)));
            if neg {
                i += 1;
            }
            let start = i;
            let mut end = None;
            let mut j = i;
            while j < p.len() {
                if p[j].0 == '[' && p.get(j + 1).map(|x| x.0) == Some(':') {
                    let mut k = j + 2;
                    while k + 1 < p.len() && !(p[k].0 == ':' && p[k + 1].0 == ']') {
                        k += 1;
                    }
                    j = k + 2;
                    continue;
                }
                if p[j].0 == ']' && j > start {
                    end = Some(j);
                    break;
                }
                j += 1;
            }
            let Some(end) = end else {
                return s[0] == '[' && old(&p[1..], &s[1..]);
            };
            let set: Vec<char> = p[start..end].iter().map(|x| x.0).collect();
            let c = s[0];
            let mut matched = false;
            let mut k = 0;
            while k < set.len() {
                if set[k] == '['
                    && set.get(k + 1) == Some(&':')
                    && let Some(close) = (k + 2..set.len().saturating_sub(1))
                        .find(|&m| set[m] == ':' && set[m + 1] == ']')
                {
                    let name: String = set[k + 2..close].iter().collect();
                    matched |= class_match(&name, c);
                    k = close + 2;
                    continue;
                }
                if k + 2 < set.len() && set[k + 1] == '-' {
                    if set[k] <= c && c <= set[k + 2] {
                        matched = true;
                    }
                    k += 3;
                } else {
                    if set[k] == c {
                        matched = true;
                    }
                    k += 1;
                }
            }
            matched != neg && old(&p[end + 1..], &s[1..])
        }
        Some(&(c, _)) => !s.is_empty() && s[0] == c && old(&p[1..], &s[1..]),
    }
}

/// Every string over `alphabet` of length 0..=max.
fn all(alphabet: &[char], max: usize) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut layer = vec![String::new()];
    for _ in 0..max {
        let mut next = Vec::new();
        for s in &layer {
            for c in alphabet {
                next.push(format!("{s}{c}"));
            }
        }
        out.extend(next.iter().cloned());
        layer = next;
    }
    out
}

#[test]
fn agrees_with_the_recursive_matcher_on_small_patterns() {
    let patterns = all(&['a', 'b', '*', '?', '[', ']', '!', '-'], 4);
    let subjects = all(&['a', 'b', '-', '['], 3);
    let mut n = 0;
    for p in &patterns {
        let pa = active(p);
        for s in &subjects {
            let sc = chars(s);
            assert_eq!(fnmatch(&pa, &sc), old(&pa, &sc), "pattern {p:?} on {s:?}");
            n += 1;
        }
    }
    assert!(n > 100_000, "{n} pairs");
}

#[test]
fn classes_and_ranges_still_match() {
    for (p, s, want) in [
        ("[[:digit:]]*", "7up", true),
        ("[[:alpha:]]", "7", false),
        ("[!a-c]", "d", true),
        ("[^a-c]", "b", false),
        ("a[", "a[", true),
        ("[]]", "]", true),
        ("*.txt", "notes.txt", true),
        ("*.txt", "notes.md", false),
    ] {
        assert_eq!(fnmatch(&active(p), &chars(s)), want, "{p:?} on {s:?}");
    }
}

/// B1: a 10,000-character pattern used to recurse once per character.
#[test]
fn a_ten_thousand_character_pattern_does_not_recurse() {
    let s = "a".repeat(10_000);
    let literal: Vec<(char, bool)> = s.chars().map(|c| (c, false)).collect();
    assert!(fnmatch(&literal, &chars(&s)));
    let mut miss = s.clone();
    miss.push('b');
    assert!(!fnmatch(&literal, &chars(&miss)));
    assert!(fnmatch(&active(&format!("{s}*")), &chars(&miss)));
    // Far past any thread's stack for a matcher that recurses per character.
    let big = "a".repeat(200_000);
    let literal: Vec<(char, bool)> = big.chars().map(|c| (c, false)).collect();
    assert!(fnmatch(&literal, &chars(&big)));
}

/// B2: `*a*a*a*a*a*a*a*a*a*a*b` on 40 `a`s backtracked exponentially.
#[test]
fn many_stars_finish_in_bounded_time() {
    let p = active(&format!("{}b", "*a".repeat(10)));
    let s = chars(&"a".repeat(40));
    let t = std::time::Instant::now();
    assert!(!fnmatch(&p, &s));
    let mut hit = s.clone();
    hit.push('b');
    assert!(fnmatch(&p, &hit));
    let took = t.elapsed();
    assert!(took < std::time::Duration::from_millis(500), "{took:?}");
    // Long input too: 10 stars over 10,000 characters.
    let long = chars(&"a".repeat(10_000));
    let t = std::time::Instant::now();
    assert!(!fnmatch(&p, &long));
    assert!(
        t.elapsed() < std::time::Duration::from_secs(1),
        "{:?}",
        t.elapsed()
    );
}

/// R1: inside a bracket expression an inactive (quoted or escaped)
/// character is a literal member, never `!`, `-` or the closing `]`.
#[test]
fn inactive_characters_in_a_bracket_are_literal_members() {
    let pat = |spec: &[(char, bool)]| spec.to_vec();
    // [a"-"c]: members a, -, c.
    let p = pat(&[
        ('[', true),
        ('a', true),
        ('-', false),
        ('c', true),
        (']', true),
    ]);
    assert!(fnmatch(&p, &chars("-")));
    assert!(!fnmatch(&p, &chars("b")));
    // [\!x]: members !, x.
    let p = pat(&[('[', true), ('!', false), ('x', true), (']', true)]);
    assert!(fnmatch(&p, &chars("x")));
    assert!(fnmatch(&p, &chars("!")));
    assert!(!fnmatch(&p, &chars("y")));
    // [\*]: member *.
    let p = pat(&[('[', true), ('*', false), (']', true)]);
    assert!(fnmatch(&p, &chars("*")));
    assert!(!fnmatch(&p, &chars("a")));
}

/// The decision to glob (kapsel_plan::sem::has_pattern, also used by the
/// check stage) agrees with what the matcher parses, on every pattern up to
/// 5 elements over `[ ] ! ^ : * ? a`, each active or not.
#[test]
fn has_pattern_agrees_with_the_matcher() {
    let symbols: Vec<(char, bool)> = ['[', ']', '!', '^', ':', '*', '?', 'a']
        .iter()
        .flat_map(|&c| [(c, true), (c, false)])
        .collect();
    let n = symbols.len();
    let mut checked = 0usize;
    for len in 0..=5u32 {
        for mut k in 0..n.pow(len) {
            let mut p = Vec::with_capacity(len as usize);
            for _ in 0..len {
                p.push(symbols[k % n]);
                k /= n;
            }
            assert_eq!(
                super::has_pattern(&p),
                super::matcher_sees_pattern(&p),
                "{p:?}"
            );
            checked += 1;
        }
    }
    assert_eq!(checked, (0..=5u32).map(|l| n.pow(l)).sum::<usize>());
}
