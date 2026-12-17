use super::*;

fn dt(s: &str) -> NaiveDateTime {
    parse_ical_datetime(s).unwrap().0
}

fn floating(t: NaiveDateTime) -> i64 {
    t.and_utc().timestamp()
}

/// The first `n` occurrences (or all, if fewer) as "YYYYMMDDTHHMMSS".
fn occ(rule: &str, start: &str, n: usize) -> Vec<String> {
    occ_tz(rule, start, n, &floating)
}

fn occ_tz(rule: &str, start: &str, n: usize, to_utc: &dyn Fn(NaiveDateTime) -> i64) -> Vec<String> {
    let r = Rule::parse(rule).unwrap();
    RuleIter::new(&r, dt(start), to_utc).take(n).map(|t| t.format("%Y%m%dT%H%M%S").to_string()).collect()
}

fn dates(list: &[&str], time: &str) -> Vec<String> {
    list.iter().map(|d| format!("{d}T{time}")).collect()
}

#[test]
fn dav_recur_rfc_daily_weekly() {
    assert_eq!(occ("FREQ=DAILY;COUNT=10", "19970902T090000", 99), dates(&["19970902", "19970903", "19970904", "19970905", "19970906", "19970907", "19970908", "19970909", "19970910", "19970911"], "090000"));
    assert_eq!(occ("FREQ=DAILY;INTERVAL=10;COUNT=5", "19970902T090000", 99), dates(&["19970902", "19970912", "19970922", "19971002", "19971012"], "090000"));
    assert_eq!(occ("FREQ=DAILY;INTERVAL=2", "19970902T090000", 4), dates(&["19970902", "19970904", "19970906", "19970908"], "090000"));
    assert_eq!(
        occ("FREQ=WEEKLY;COUNT=10", "19970902T090000", 99),
        dates(&["19970902", "19970909", "19970916", "19970923", "19970930", "19971007", "19971014", "19971021", "19971028", "19971104"], "090000")
    );
    // New York in September is UTC-4.
    let ny = |t: NaiveDateTime| t.and_utc().timestamp() + 4 * 3600;
    assert_eq!(
        occ_tz("FREQ=WEEKLY;UNTIL=19971007T000000Z;WKST=SU;BYDAY=TU,TH", "19970902T090000", 99, &ny),
        dates(&["19970902", "19970904", "19970909", "19970911", "19970916", "19970918", "19970923", "19970925", "19970930", "19971002"], "090000")
    );
    let got = occ_tz("FREQ=WEEKLY;INTERVAL=2;UNTIL=19971224T000000Z;WKST=SU;BYDAY=MO,WE,FR", "19970901T090000", 99, &ny);
    assert_eq!(
        got,
        dates(
            &[
                "19970901", "19970903", "19970905", "19970915", "19970917", "19970919", "19970929", "19971001", "19971003", "19971013", "19971015", "19971017", "19971027",
                "19971029", "19971031", "19971110", "19971112", "19971114", "19971124", "19971126", "19971128", "19971208", "19971210", "19971212", "19971222"
            ],
            "090000"
        )
    );
    // Every day in January for three years (UNTIL in UTC, New York in winter is UTC-5).
    let ny_winter = |t: NaiveDateTime| t.and_utc().timestamp() + 5 * 3600;
    let all = occ_tz("FREQ=YEARLY;UNTIL=20000131T140000Z;BYMONTH=1;BYDAY=SU,MO,TU,WE,TH,FR,SA", "19980101T090000", 999, &ny_winter);
    assert_eq!(all.len(), 93);
    assert_eq!(all.last().unwrap(), "20000131T090000");
}

#[test]
fn dav_recur_rfc_wkst_changes_the_result() {
    assert_eq!(occ("FREQ=WEEKLY;INTERVAL=2;COUNT=4;BYDAY=TU,SU;WKST=MO", "19970805T090000", 99), dates(&["19970805", "19970810", "19970819", "19970824"], "090000"));
    assert_eq!(occ("FREQ=WEEKLY;INTERVAL=2;COUNT=4;BYDAY=TU,SU;WKST=SU", "19970805T090000", 99), dates(&["19970805", "19970817", "19970819", "19970831"], "090000"));
}

#[test]
fn dav_recur_rfc_monthly() {
    assert_eq!(
        occ("FREQ=MONTHLY;COUNT=10;BYDAY=1FR", "19970905T090000", 99),
        dates(&["19970905", "19971003", "19971107", "19971205", "19980102", "19980206", "19980306", "19980403", "19980501", "19980605"], "090000")
    );
    assert_eq!(
        occ("FREQ=MONTHLY;INTERVAL=2;COUNT=10;BYDAY=1SU,-1SU", "19970907T090000", 99),
        dates(&["19970907", "19970928", "19971102", "19971130", "19980104", "19980125", "19980301", "19980329", "19980503", "19980531"], "090000")
    );
    assert_eq!(occ("FREQ=MONTHLY;COUNT=6;BYDAY=-2MO", "19970922T090000", 99), dates(&["19970922", "19971020", "19971117", "19971222", "19980119", "19980216"], "090000"));
    assert_eq!(occ("FREQ=MONTHLY;BYMONTHDAY=-3", "19970928T090000", 6), dates(&["19970928", "19971029", "19971128", "19971229", "19980129", "19980226"], "090000"));
    assert_eq!(
        occ("FREQ=MONTHLY;COUNT=10;BYMONTHDAY=2,15", "19970902T090000", 99),
        dates(&["19970902", "19970915", "19971002", "19971015", "19971102", "19971115", "19971202", "19971215", "19980102", "19980115"], "090000")
    );
    // Friday the 13th (DTSTART itself is excluded in the RFC with an EXDATE).
    let f13 = occ("FREQ=MONTHLY;BYDAY=FR;BYMONTHDAY=13", "19970902T090000", 6);
    assert_eq!(&f13[1..], &dates(&["19980213", "19980313", "19981113", "19990813", "20001013"], "090000")[..]);
    // The first Saturday that follows the first Sunday of the month.
    assert_eq!(
        occ("FREQ=MONTHLY;BYDAY=SA;BYMONTHDAY=7,8,9,10,11,12,13", "19970913T090000", 10),
        dates(&["19970913", "19971011", "19971108", "19971213", "19980110", "19980207", "19980307", "19980411", "19980509", "19980613"], "090000")
    );
    assert_eq!(occ("FREQ=MONTHLY;COUNT=3;BYDAY=TU,WE,TH;BYSETPOS=3", "19970904T090000", 99), dates(&["19970904", "19971007", "19971106"], "090000"));
    assert_eq!(
        occ("FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-2", "19970929T090000", 7),
        dates(&["19970929", "19971030", "19971127", "19971230", "19980129", "19980226", "19980330"], "090000")
    );
    // Invalid dates (30 February) are skipped, not moved.
    assert_eq!(occ("FREQ=MONTHLY;BYMONTHDAY=15,30;COUNT=5", "20070115T090000", 99), dates(&["20070115", "20070130", "20070215", "20070315", "20070330"], "090000"));
}

#[test]
fn dav_recur_rfc_yearly() {
    assert_eq!(
        occ("FREQ=YEARLY;COUNT=10;BYMONTH=6,7", "19970610T090000", 99),
        dates(&["19970610", "19970710", "19980610", "19980710", "19990610", "19990710", "20000610", "20000710", "20010610", "20010710"], "090000")
    );
    assert_eq!(
        occ("FREQ=YEARLY;INTERVAL=3;COUNT=10;BYYEARDAY=1,100,200", "19970101T090000", 99),
        dates(&["19970101", "19970410", "19970719", "20000101", "20000409", "20000718", "20030101", "20030410", "20030719", "20060101"], "090000")
    );
    assert_eq!(occ("FREQ=YEARLY;BYDAY=20MO", "19970519T090000", 3), dates(&["19970519", "19980518", "19990517"], "090000"));
    assert_eq!(occ("FREQ=YEARLY;BYWEEKNO=20;BYDAY=MO", "19970512T090000", 3), dates(&["19970512", "19980511", "19990517"], "090000"));
    assert_eq!(
        occ("FREQ=YEARLY;BYMONTH=3;BYDAY=TH", "19970313T090000", 11),
        dates(&["19970313", "19970320", "19970327", "19980305", "19980312", "19980319", "19980326", "19990304", "19990311", "19990318", "19990325"], "090000")
    );
    assert_eq!(
        occ("FREQ=YEARLY;INTERVAL=4;BYMONTH=11;BYDAY=TU;BYMONTHDAY=2,3,4,5,6,7,8", "19961105T090000", 3),
        dates(&["19961105", "20001107", "20041102"], "090000")
    );
}

#[test]
fn dav_recur_rfc_sub_daily() {
    assert_eq!(
        occ("FREQ=MINUTELY;INTERVAL=15;COUNT=6", "19970902T090000", 99),
        vec!["19970902T090000", "19970902T091500", "19970902T093000", "19970902T094500", "19970902T100000", "19970902T101500"]
    );
    assert_eq!(occ("FREQ=MINUTELY;INTERVAL=90;COUNT=4", "19970902T090000", 99), vec!["19970902T090000", "19970902T103000", "19970902T120000", "19970902T133000"]);
    assert_eq!(occ("FREQ=HOURLY;INTERVAL=3;UNTIL=19970902T170000", "19970902T090000", 99), vec!["19970902T090000", "19970902T120000", "19970902T150000"]);
    let a = occ("FREQ=DAILY;BYHOUR=9,10,11,12,13,14,15,16;BYMINUTE=0,20,40", "19970902T090000", 30);
    let b = occ("FREQ=MINUTELY;INTERVAL=20;BYHOUR=9,10,11,12,13,14,15,16", "19970902T090000", 30);
    assert_eq!(a, b);
    assert_eq!(a[23], "19970902T164000");
    assert_eq!(a[24], "19970903T090000");
}

#[test]
fn dav_recur_last_friday_of_the_month() {
    assert_eq!(
        occ("FREQ=MONTHLY;BYDAY=-1FR", "20260130T100000", 12),
        dates(&["20260130", "20260227", "20260327", "20260424", "20260529", "20260626", "20260731", "20260828", "20260925", "20261030", "20261127", "20261225"], "100000")
    );
}

#[test]
fn dav_recur_last_weekday_of_the_month() {
    assert_eq!(
        occ("FREQ=MONTHLY;BYDAY=MO,TU,WE,TH,FR;BYSETPOS=-1", "20260130T100000", 12),
        dates(&["20260130", "20260227", "20260331", "20260430", "20260529", "20260630", "20260731", "20260831", "20260930", "20261030", "20261130", "20261231"], "100000")
    );
}

#[test]
fn dav_recur_monthly_on_the_31st_skips_short_months() {
    assert_eq!(occ("FREQ=MONTHLY", "20260131T080000", 7), dates(&["20260131", "20260331", "20260531", "20260731", "20260831", "20261031", "20261231"], "080000"));
}

#[test]
fn dav_recur_yearly_on_29_february() {
    assert_eq!(occ("FREQ=YEARLY", "20240229T000000", 4), dates(&["20240229", "20280229", "20320229", "20360229"], "000000"));
    // 2100 isn't a leap year.
    let r = occ("FREQ=YEARLY", "20960229T000000", 2);
    assert_eq!(r, dates(&["20960229", "21040229"], "000000"));
}

/// Samsung Calendar (through DAVx5) writes a yearly all-day event as YEARLY with
/// BYMONTHDAY and no BYMONTH. Strictly that is the 6th of every month; Nextcloud
/// (sabre/vobject) and the phone take it as once a year in DTSTART's month, and so do we.
#[test]
fn dav_recur_yearly_bymonthday_without_bymonth_keeps_dtstart_month() {
    let samsung = "FREQ=YEARLY;WKST=MO;INTERVAL=1;BYMONTHDAY=6";
    assert_eq!(occ(samsung, "20000306", 4), dates(&["20000306", "20010306", "20020306", "20030306"], "000000"));
    assert_eq!(occ(&format!("RRULE:{samsung}"), "20261106T093000", 3), dates(&["20261106", "20271106", "20281106"], "093000"));
    assert_eq!(occ("FREQ=YEARLY;BYMONTHDAY=6;COUNT=3", "20000306", 99), dates(&["20000306", "20010306", "20020306"], "000000"));
    assert_eq!(occ("FREQ=YEARLY;INTERVAL=2;BYMONTHDAY=6", "20000306", 3), dates(&["20000306", "20020306", "20040306"], "000000"));
    // Several days, and counting from the end of DTSTART's month.
    assert_eq!(occ("FREQ=YEARLY;BYMONTHDAY=1,15", "20000301", 4), dates(&["20000301", "20000315", "20010301", "20010315"], "000000"));
    assert_eq!(occ("FREQ=YEARLY;BYMONTHDAY=-1", "20000229", 3), dates(&["20000229", "20010228", "20020228"], "000000"));
    // skip_to (used for list_events windows) agrees.
    let r = Rule::parse(samsung).unwrap();
    assert_eq!(next_after(&r, dt("20000306"), dt("20260401T000000"), &floating), Some(dt("20270306")));
}

/// Rules that already say which months, and other frequencies, expand as before.
#[test]
fn dav_recur_bymonthday_unchanged_elsewhere() {
    assert_eq!(occ("FREQ=YEARLY;WKST=MO;INTERVAL=1;BYMONTH=1;BYMONTHDAY=6", "20000106", 3), dates(&["20000106", "20010106", "20020106"], "000000"));
    assert_eq!(occ("FREQ=YEARLY;BYMONTH=1,7;BYMONTHDAY=6", "20000106", 4), dates(&["20000106", "20000706", "20010106", "20010706"], "000000"));
    // A rule naming a month other than DTSTART's still uses its own months.
    assert_eq!(occ("FREQ=YEARLY;BYMONTH=4;BYMONTHDAY=6", "20000306", 3), dates(&["20000306", "20000406", "20010406"], "000000"));
    assert_eq!(occ("FREQ=MONTHLY;BYMONTHDAY=6", "20000306", 4), dates(&["20000306", "20000406", "20000506", "20000606"], "000000"));
    assert_eq!(occ("FREQ=DAILY;BYMONTHDAY=6", "20000306", 3), dates(&["20000306", "20000406", "20000506"], "000000"));
    // With BYDAY the whole year is still searched: every Friday the 13th.
    assert_eq!(
        occ("FREQ=YEARLY;BYMONTHDAY=13;BYDAY=FR", "19980213T090000", 5),
        dates(&["19980213", "19980313", "19981113", "19990813", "20001013"], "090000")
    );
    // BYYEARDAY and BYWEEKNO already pick the days of the year.
    assert_eq!(occ("FREQ=YEARLY;BYYEARDAY=1,100;BYMONTHDAY=1,9", "20000101", 3), dates(&["20000101", "20000409", "20010101"], "000000"));
}

#[test]
fn dav_recur_bysetpos_applies_to_the_whole_first_period() {
    // Week of Wed 26 Aug 2020 (WKST=WE): candidates 26th, 28th, 29th; the second is the
    // 28th even though DTSTART is the 27th, and the 26th isn't returned.
    let got = occ("FREQ=WEEKLY;BYDAY=WE,FR,SA;BYSETPOS=2;WKST=WE", "20200827T103000", 3);
    assert_eq!(got, vec!["20200827T103000", "20200828T103000", "20200904T103000"]);
}

#[test]
fn dav_recur_plain_and_ordinal_weekdays_are_a_union() {
    // Every Friday, plus (redundantly) the second-to-last one.
    let got = occ("FREQ=MONTHLY;BYDAY=-2FR,FR", "20260102T090000", 6);
    assert_eq!(got, dates(&["20260102", "20260109", "20260116", "20260123", "20260130", "20260206"], "090000"));
    // The last Friday and every Monday.
    let got = occ("FREQ=MONTHLY;BYDAY=-1FR,MO", "20260105T090000", 6);
    assert_eq!(got, dates(&["20260105", "20260112", "20260119", "20260126", "20260130", "20260202"], "090000"));
}

#[test]
fn dav_recur_until_date_and_count() {
    assert_eq!(occ("FREQ=DAILY;UNTIL=20261103", "20261101T090000", 99).len(), 3);
    assert_eq!(occ("FREQ=WEEKLY;BYDAY=MO,WE;COUNT=3", "20261102T090000", 99), dates(&["20261102", "20261104", "20261109"], "090000"));
    // DTSTART counts even when it doesn't match the rule.
    assert_eq!(occ("FREQ=WEEKLY;BYDAY=FR;COUNT=2", "20261102T090000", 99), dates(&["20261102", "20261106"], "090000"));
}

#[test]
fn dav_recur_impossible_rule_terminates() {
    assert_eq!(occ("FREQ=YEARLY;BYMONTH=2;BYMONTHDAY=30", "20260101T000000", 5), vec!["20260101T000000"]);
    assert_eq!(occ("FREQ=HOURLY;BYMONTH=2;BYMONTHDAY=31", "20260101T000000", 5), vec!["20260101T000000"]);
    assert_eq!(occ("FREQ=MINUTELY;BYMONTHDAY=31;BYMONTH=4", "20260101T000000", 5), vec!["20260101T000000"]);
}

#[test]
fn dav_recur_hostile_rules_are_refused_or_bounded() {
    let hours = (0..24).map(|h| h.to_string()).collect::<Vec<_>>().join(",");
    let minutes = (0..60).map(|m| m.to_string()).collect::<Vec<_>>().join(",");
    // 366 days x 24 x 60 per period: refused outright.
    let err = Rule::parse(&format!("FREQ=YEARLY;BYHOUR={hours};BYMINUTE={minutes}")).unwrap_err();
    assert!(err.to_string().contains("at most 10000"), "{err}");
    assert!(Rule::parse(&format!("FREQ=MONTHLY;BYHOUR={hours};BYMINUTE={minutes};BYSECOND={minutes}")).is_err());
    // Duplicates don't count twice, and a daily 24 x 60 grid is fine.
    let r = Rule::parse(&format!("FREQ=DAILY;BYHOUR={hours},{hours};BYMINUTE={minutes};BYDAY=MO,MO,MO")).unwrap();
    assert_eq!(r.by_hour.len(), 24);
    assert_eq!(r.by_day.len(), 1);
    // A filter that never matches stops within bounded time.
    let start = std::time::Instant::now();
    for rule in ["FREQ=DAILY;BYMONTHDAY=31;BYMONTH=2", "FREQ=WEEKLY;BYMONTHDAY=30;BYMONTH=2;BYDAY=MO", "FREQ=MINUTELY;INTERVAL=60;BYMINUTE=30", "FREQ=SECONDLY;INTERVAL=7200;BYMINUTE=5"] {
        assert_eq!(occ(rule, "20260101T000000", 3), vec!["20260101T000000"], "{rule}");
    }
    assert!(start.elapsed() < std::time::Duration::from_secs(20), "took {:?}", start.elapsed());
    // Nothing is produced more than 1,000 years after DTSTART.
    let r = Rule::parse("FREQ=YEARLY;INTERVAL=7").unwrap();
    let last = RuleIter::new(&r, dt("20260101T000000"), &floating).last().unwrap();
    assert!(last.year() <= 3026, "{last}");
}

#[test]
fn dav_recur_parse_and_print() {
    let r = Rule::parse("RRULE:freq=monthly;interval=2;byday=+1MO,-1FR,TU;bysetpos=1;wkst=SU;X-FOO=1").unwrap();
    assert_eq!(r.by_day, vec![(1, Weekday::Mon), (-1, Weekday::Fri), (0, Weekday::Tue)]);
    assert_eq!(r.to_ical(), "FREQ=MONTHLY;INTERVAL=2;BYDAY=1MO,-1FR,TU;BYSETPOS=1;WKST=SU");
    for bad in ["", "INTERVAL=2", "FREQ=FORTNIGHTLY", "FREQ=DAILY;BYMONTH=13", "FREQ=DAILY;BYDAY=XX", "FREQ=DAILY;BYDAY=0MO", "FREQ=DAILY;UNTIL=soon", "FREQ=YEARLY;RSCALE=CHINESE", "FREQ=DAILY;BYDAY=é"] {
        assert!(Rule::parse(bad).is_err(), "{bad}");
    }
}

#[test]
fn dav_recur_skip_to_matches_full_iteration() {
    let rules = [
        "FREQ=DAILY",
        "FREQ=DAILY;INTERVAL=3",
        "FREQ=WEEKLY;INTERVAL=2;BYDAY=MO,TH",
        "FREQ=MONTHLY;BYDAY=-1FR",
        "FREQ=MONTHLY;INTERVAL=5;BYMONTHDAY=31",
        "FREQ=YEARLY;BYMONTH=2;BYMONTHDAY=29",
        "FREQ=HOURLY;INTERVAL=7",
        "FREQ=MINUTELY;INTERVAL=97;BYHOUR=9",
    ];
    let start = dt("20100105T093000");
    for rule in rules {
        let r = Rule::parse(rule).unwrap();
        for from in ["20120101T000000", "20260715T120000", "20100105T093000", "20100106T000000"] {
            let from = dt(from);
            let to = from + Duration::days(400);
            let full: Vec<_> = RuleIter::new(&r, start, &floating).skip_while(|t| *t < from).take_while(|t| *t <= to).collect();
            let mut it = RuleIter::new(&r, start, &floating);
            it.skip_to(from);
            let fast: Vec<_> = it.skip_while(|t| *t < from).take_while(|t| *t <= to).collect();
            assert_eq!(full, fast, "{rule} from {from}");
        }
    }
}

#[test]
fn dav_recur_next_after() {
    let r = Rule::parse("FREQ=MONTHLY;BYDAY=-1FR;COUNT=3").unwrap();
    let s = dt("20260130T100000");
    assert_eq!(next_after(&r, s, s, &floating), Some(dt("20260227T100000")));
    assert_eq!(next_after(&r, s, dt("20260327T100000"), &floating), None);
}

#[test]
fn dav_recur_week_numbers() {
    // ISO weeks: 2026-01-01 is a Thursday, so it's in week 1; 2027-01-01 (Friday) is week 53 of 2026.
    assert_eq!(week_number(NaiveDate::from_ymd_opt(2026, 1, 1).unwrap(), Weekday::Mon), Some((1, 53)));
    assert_eq!(week_number(NaiveDate::from_ymd_opt(2027, 1, 1).unwrap(), Weekday::Mon), Some((53, 53)));
    assert_eq!(week_number(NaiveDate::from_ymd_opt(2024, 12, 30).unwrap(), Weekday::Mon), Some((1, 52)));
}

/// Generate random rules and check our expansion against calcard's (a port of the
/// rust-rrule / python-dateutil engine), as an independent oracle.
#[test]
fn dav_recur_agrees_with_calcard() {
    use calcard::common::timezone::Tz;
    use calcard::icalendar::ICalendar;
    let mut rng = tests_rng(0xC0FF_EE11);
    let mut pick = |n: u64| -> u64 { rng() % n };
    let days = ["MO", "TU", "WE", "TH", "FR", "SA", "SU"];
    let mut compared = 0;
    for _ in 0..1000 {
        let freq = ["DAILY", "WEEKLY", "MONTHLY", "YEARLY", "HOURLY"][pick(5) as usize];
        let mut parts = vec![format!("FREQ={freq}")];
        if pick(3) == 0 {
            parts.push(format!("INTERVAL={}", 1 + pick(4)));
        }
        if pick(2) == 0 {
            let n = 1 + pick(3);
            let list: Vec<String> = (0..n)
                .map(|_| {
                    let d = days[pick(7) as usize];
                    if (freq == "MONTHLY" || freq == "YEARLY") && pick(2) == 0 {
                        let o = [1, 2, 3, -1, -2][pick(5) as usize];
                        format!("{o}{d}")
                    } else {
                        d.to_string()
                    }
                })
                .collect();
            parts.push(format!("BYDAY={}", list.join(",")));
        }
        // (Hourly rules with day filters are slow in calcard's debug build; the sub-daily
        // day filtering has its own tests.)
        if freq != "HOURLY" && pick(4) == 0 {
            let n = 1 + pick(3);
            let list: Vec<String> = (0..n).map(|_| [1, 2, 13, 15, 28, 29, 30, 31, -1, -2][pick(10) as usize].to_string()).collect();
            parts.push(format!("BYMONTHDAY={}", list.join(",")));
        }
        if freq != "HOURLY" && pick(4) == 0 {
            let n = 1 + pick(2);
            let list: Vec<String> = (0..n).map(|_| (1 + pick(12)).to_string()).collect();
            parts.push(format!("BYMONTH={}", list.join(",")));
        }
        if freq == "YEARLY" && pick(8) == 0 {
            parts.push(format!("BYYEARDAY={}", [1, 60, 100, 200, 365, 366, -1, -100][pick(8) as usize]));
        }
        // BYSETPOS only where the period has several candidates (calcard spins for a
        // long time on rules that can never match).
        if parts.iter().any(|p| p.starts_with("BYDAY=") && p.contains(',')) && pick(3) == 0 {
            parts.push(format!("BYSETPOS={}", [1, 2, -1, -2][pick(4) as usize]));
        }
        if freq != "HOURLY" && pick(6) == 0 {
            parts.push(format!("BYHOUR={},{}", pick(24), pick(24)));
        }
        if pick(5) == 0 {
            parts.push(format!("WKST={}", days[pick(7) as usize]));
        }
        let rule = parts.join(";");
        // A yearly BYMONTHDAY rule with no month follows Nextcloud rather than calcard's
        // strict reading; that case has its own test.
        let has = |k: &str| parts.iter().any(|p| p.starts_with(k));
        if freq == "YEARLY" && has("BYMONTHDAY=") && !has("BYMONTH=") && !has("BYYEARDAY=") && !has("BYDAY=") {
            continue;
        }
        // calcard drops plain weekdays when ordinal ones are also given (BYDAY=-2FR,FR);
        // RFC 5545 and sabre/vobject take the union. That case has its own test.
        if let Some(by_day) = parts.iter().find(|p| p.starts_with("BYDAY=")) {
            let toks: Vec<&str> = by_day[6..].split(',').collect();
            let plain = toks.iter().any(|t| t.len() == 2);
            let ordinal = toks.iter().any(|t| t.len() > 2);
            if plain && ordinal {
                continue;
            }
        }
        let start = format!("20{:02}{:02}{:02}T{:02}{:02}00", 20 + pick(10), 1 + pick(12), 1 + pick(28), pick(24), [0, 30][pick(2) as usize]);
        let ics = format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:x\r\nDTSTART:{start}\r\nDURATION:PT1H\r\nRRULE:{rule}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n");
        // Rules that rarely match make calcard spin to its iteration cap; our
        // termination on those has its own test.
        let r = Rule::parse(&rule).unwrap();
        let soon = dt(&start) + Duration::days(3 * 366);
        if RuleIter::new(&r, dt(&start), &floating).take_while(|t| *t < soon).take(6).count() < 6 {
            continue;
        }
        let Ok(cal) = ICalendar::parse(&ics) else { continue };
        let limit = 60;
        let exp = cal.expand_dates(Tz::Floating, limit);
        if !exp.errors.is_empty() {
            continue;
        }
        let theirs: Vec<NaiveDateTime> = exp.events.iter().map(|e| e.start.naive_local()).collect();
        let s = dt(&start);
        // calcard drops a DTSTART that doesn't match the rule (we keep it, as Nextcloud
        // does) and applies BYSETPOS in DTSTART's own period after dropping earlier
        // candidates (RFC 5545 applies it to the whole period, as we do). So compare from
        // the following year on.
        let cut = NaiveDate::from_ymd_opt(s.year() + 1, 1, 1).unwrap().and_time(NaiveTime::MIN);
        let s = s.max(cut);
        let ours: Vec<NaiveDateTime> = RuleIter::new(&r, dt(&start), &floating).filter(|t| *t > s).take(theirs.iter().filter(|t| **t > s).count()).collect();
        let theirs: Vec<NaiveDateTime> = theirs.into_iter().filter(|t| *t > s).collect();
        let horizon = theirs.last().copied();
        let ours_more: Vec<NaiveDateTime> = match horizon {
            Some(h) => RuleIter::new(&r, dt(&start), &floating).take_while(|t| *t <= h).filter(|t| *t > s).collect(),
            None => ours.clone(),
        };
        assert_eq!(ours_more, theirs, "rule {rule} from {start}");
        compared += 1;
    }
    assert!(compared > 600, "only {compared} rules compared");
}
