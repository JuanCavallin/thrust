//! Hidden acceptance tests for the single-chain benchmark: copied in after a run, never shown to it.

use semverlite::comparator::{Comparator, Op};
use semverlite::req::Req;
use semverlite::select::{max_satisfying, min_satisfying};
use semverlite::version::Version;

fn v(s: &str) -> Version {
    Version::parse(s).unwrap()
}

#[test]
fn version_parses_and_displays() {
    assert_eq!(v("1.2.3"), Version { major: 1, minor: 2, patch: 3 });
    assert_eq!(v("0.0.0"), Version::new(0, 0, 0));
    assert_eq!(v("10.20.30").to_string(), "10.20.30");
}

#[test]
fn version_rejects_bad_input() {
    for bad in ["", "1", "1.2", "1.2.3.4", "01.2.3", "1.02.3", "1.2.-3", "a.b.c", "1.2.3 ", " 1.2.3", "1..3", "+1.2.3", "99999999999999999999.0.0"] {
        assert!(Version::parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn version_orders_numerically() {
    assert!(v("1.10.0") > v("1.9.9"));
    assert!(v("2.0.0") > v("1.99.99"));
    assert!(v("0.0.1") < v("0.1.0"));
    let mut vs = vec![v("1.0.10"), v("1.0.2"), v("0.9.0")];
    vs.sort();
    assert_eq!(vs, vec![v("0.9.0"), v("1.0.2"), v("1.0.10")]);
}

#[test]
fn comparator_parses_each_op() {
    let cases = [("=1.2.3", Op::Eq), ("1.2.3", Op::Eq), (">1.2.3", Op::Gt), (">=1.2.3", Op::Ge), ("<1.2.3", Op::Lt), ("<=1.2.3", Op::Le), ("^1.2.3", Op::Caret), ("~1.2.3", Op::Tilde)];
    for (s, op) in cases {
        assert_eq!(Comparator::parse(s).unwrap(), Comparator { op, version: v("1.2.3") }, "{s}");
    }
    for bad in ["", ">=", "> 1.2.3", "=>1.2.3", "!1.2.3", "^1.2"] {
        assert!(Comparator::parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn comparator_ranges() {
    let m = |c: &str, s: &str| Comparator::parse(c).unwrap().matches(&v(s));
    assert!(m(">=1.2.3", "1.2.3") && !m(">1.2.3", "1.2.3") && m(">1.2.3", "1.2.4"));
    assert!(m("<=1.2.3", "1.2.3") && !m("<1.2.3", "1.2.3") && m("<1.2.3", "1.2.2"));
    assert!(m("1.2.3", "1.2.3") && !m("=1.2.3", "1.2.4"));
}

#[test]
fn comparator_caret_and_tilde() {
    let m = |c: &str, s: &str| Comparator::parse(c).unwrap().matches(&v(s));
    assert!(m("^1.2.3", "1.2.3") && m("^1.2.3", "1.9.0") && !m("^1.2.3", "2.0.0") && !m("^1.2.3", "1.2.2"));
    assert!(m("^0.2.3", "0.2.9") && !m("^0.2.3", "0.3.0"));
    assert!(m("^0.0.3", "0.0.3") && !m("^0.0.3", "0.0.4"));
    assert!(m("~1.2.3", "1.2.9") && !m("~1.2.3", "1.3.0") && !m("~1.2.3", "1.2.2"));
    assert!(m("~0.0.1", "0.0.5") && !m("~0.0.1", "0.1.0"));
}

#[test]
fn req_all_comparators_must_match() {
    let r = Req::parse(">=1.2.0 <2.0.0").unwrap();
    assert!(r.matches(&v("1.2.0")) && r.matches(&v("1.99.0")));
    assert!(!r.matches(&v("2.0.0")) && !r.matches(&v("1.1.9")));
    let spaced = Req::parse("  >=1.0.0   <1.5.0 ").unwrap();
    assert_eq!(spaced.alternatives.len(), 1);
    assert_eq!(spaced.alternatives[0].len(), 2);
}

#[test]
fn req_alternatives() {
    let r = Req::parse("^1.0.0 || >=3.0.0 <3.1.0||=0.1.0").unwrap();
    assert_eq!(r.alternatives.len(), 3);
    for ok in ["1.0.0", "1.5.2", "3.0.7", "0.1.0"] {
        assert!(r.matches(&v(ok)), "{ok}");
    }
    for no in ["2.0.0", "3.1.0", "0.1.1"] {
        assert!(!r.matches(&v(no)), "{no}");
    }
}

#[test]
fn req_rejects_bad_input() {
    for bad in ["", "   ", "1.0.0 ||", "|| 1.0.0", "1.0.0 || || 2.0.0", ">=1.0", ">= 1.0.0", "1.0.0 | 2.0.0"] {
        assert!(Req::parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn select_max_and_min() {
    let vs = ["1.0.0", "1.4.2", "1.10.0", "2.0.0", "0.9.0"];
    assert_eq!(max_satisfying(&vs, "^1.0.0").unwrap(), Some(v("1.10.0")));
    assert_eq!(min_satisfying(&vs, "^1.0.0").unwrap(), Some(v("1.0.0")));
    assert_eq!(max_satisfying(&vs, "<1.0.0 || >=2.0.0").unwrap(), Some(v("2.0.0")));
    assert_eq!(min_satisfying(&vs, "<1.0.0 || >=2.0.0").unwrap(), Some(v("0.9.0")));
    assert_eq!(max_satisfying(&vs, ">=3.0.0").unwrap(), None);
    assert_eq!(max_satisfying(&[], "1.0.0").unwrap(), None);
}

#[test]
fn select_reports_bad_input() {
    assert!(max_satisfying(&["1.0.0", "bad"], ">=0.0.0").is_err());
    assert!(min_satisfying(&["1.0.0"], ">=").is_err());
}
