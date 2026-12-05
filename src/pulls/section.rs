//! Decision 3: PRs grouped by what needs you, newest activity first in each
//! group.

use crate::config::Order;
use crate::forge::{Ci, PrRow, Review};

/// In display order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    NeedsYourReview,
    YourPrsNeedAction,
    ReadyToMerge,
    WaitingOnOthers,
    Everything,
}

impl Section {
    pub const ALL: [Section; 5] = [
        Section::NeedsYourReview,
        Section::YourPrsNeedAction,
        Section::ReadyToMerge,
        Section::WaitingOnOthers,
        Section::Everything,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Section::NeedsYourReview => "Needs your review",
            Section::YourPrsNeedAction => "Your PRs needing action",
            Section::ReadyToMerge => "Ready to merge",
            Section::WaitingOnOthers => "Waiting on others",
            Section::Everything => "Everything else",
        }
    }
}

pub fn section(row: &PrRow) -> Section {
    let yours = row.you.authored;
    if row.you.review_requested && !yours {
        return Section::NeedsYourReview;
    }
    if !yours {
        return Section::Everything;
    }
    let needs_action = row.ci == Ci::Failing
        || row.review == Review::ChangesRequested
        || row.conflict
        || row.unresolved > 0;
    if needs_action {
        Section::YourPrsNeedAction
    } else if row.review == Review::Approved
        && matches!(row.ci, Ci::Passing | Ci::None)
        && !row.draft
    {
        Section::ReadyToMerge
    } else {
        Section::WaitingOnOthers
    }
}

/// `rows`, newest first, split into the groups the list shows. Empty
/// sections are left out; the flat order is one group with no header.
pub fn group<'a>(rows: &[&'a PrRow], order: Order) -> Vec<(Option<Section>, Vec<&'a PrRow>)> {
    let mut rows = rows.to_vec();
    rows.sort_by_key(|r| std::cmp::Reverse(r.updated));
    match order {
        Order::Updated => vec![(None, rows)],
        Order::NeedsYou => Section::ALL
            .iter()
            .map(|&s| {
                let in_section: Vec<_> = rows.iter().copied().filter(|r| section(r) == s).collect();
                (Some(s), in_section)
            })
            .filter(|(_, rows)| !rows.is_empty())
            .collect(),
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::forge::{Involvement, ItemRef, PrState, Size};

    pub fn row(number: u64) -> PrRow {
        PrRow {
            item: ItemRef {
                repo: "cli/cli".parse().unwrap(),
                number,
            },
            title: format!("PR {number}"),
            author: "someone".into(),
            url: format!("https://github.com/cli/cli/pull/{number}"),
            updated: jiff::Timestamp::from_second(1_700_000_000 + number as i64).unwrap(),
            state: PrState::Open,
            draft: false,
            head: "feature".into(),
            base: "main".into(),
            ci: Ci::None,
            review: Review::None,
            unresolved: 0,
            size: Size::default(),
            conflict: false,
            you: Involvement::default(),
        }
    }

    fn mine() -> PrRow {
        let mut r = row(1);
        r.you.authored = true;
        r
    }

    #[test]
    fn every_rule_in_decision_3() {
        let requested = |authored: bool| {
            let mut r = row(1);
            r.you.review_requested = true;
            r.you.authored = authored;
            r
        };
        let with = |f: fn(&mut PrRow)| {
            let mut r = mine();
            f(&mut r);
            r
        };
        let cases: Vec<(&str, PrRow, Section)> = vec![
            (
                "review requested from you",
                requested(false),
                Section::NeedsYourReview,
            ),
            (
                "review requested, draft",
                {
                    let mut r = requested(false);
                    r.draft = true;
                    r
                },
                Section::NeedsYourReview,
            ),
            (
                "yours, review requested of you too",
                requested(true),
                Section::WaitingOnOthers,
            ),
            (
                "yours, CI failing",
                with(|r| r.ci = Ci::Failing),
                Section::YourPrsNeedAction,
            ),
            (
                "yours, changes requested",
                with(|r| r.review = Review::ChangesRequested),
                Section::YourPrsNeedAction,
            ),
            (
                "yours, conflict",
                with(|r| r.conflict = true),
                Section::YourPrsNeedAction,
            ),
            (
                "yours, unresolved threads",
                with(|r| r.unresolved = 2),
                Section::YourPrsNeedAction,
            ),
            (
                "yours, approved but conflicting",
                with(|r| {
                    r.review = Review::Approved;
                    r.conflict = true;
                }),
                Section::YourPrsNeedAction,
            ),
            (
                "yours, approved, CI passing",
                with(|r| {
                    r.review = Review::Approved;
                    r.ci = Ci::Passing;
                }),
                Section::ReadyToMerge,
            ),
            (
                "yours, approved, no CI",
                with(|r| r.review = Review::Approved),
                Section::ReadyToMerge,
            ),
            (
                "yours, approved, CI running",
                with(|r| {
                    r.review = Review::Approved;
                    r.ci = Ci::Pending;
                }),
                Section::WaitingOnOthers,
            ),
            (
                "yours, approved, draft",
                with(|r| {
                    r.review = Review::Approved;
                    r.draft = true;
                }),
                Section::WaitingOnOthers,
            ),
            (
                "yours, review required",
                with(|r| r.review = Review::Required),
                Section::WaitingOnOthers,
            ),
            ("yours, nothing yet", mine(), Section::WaitingOnOthers),
            ("someone else's", row(1), Section::Everything),
            (
                "assigned to you only",
                {
                    let mut r = row(1);
                    r.you.assigned = true;
                    r
                },
                Section::Everything,
            ),
            (
                "reviewed by you only",
                {
                    let mut r = row(1);
                    r.you.reviewed = true;
                    r
                },
                Section::Everything,
            ),
        ];
        for (name, row, want) in cases {
            assert_eq!(section(&row), want, "{name}");
        }
    }

    #[test]
    fn groups_in_section_order_newest_first_and_hides_empty_sections() {
        let mut a = row(1);
        a.you.review_requested = true;
        let mut b = row(5);
        b.you.review_requested = true;
        let c = row(3);
        let rows = [&a, &c, &b];
        let groups = group(&rows, Order::NeedsYou);
        let shape: Vec<(Option<Section>, Vec<u64>)> = groups
            .iter()
            .map(|(s, rows)| (*s, rows.iter().map(|r| r.item.number).collect()))
            .collect();
        assert_eq!(
            shape,
            [
                (Some(Section::NeedsYourReview), vec![5, 1]),
                (Some(Section::Everything), vec![3]),
            ]
        );
    }

    #[test]
    fn the_updated_order_is_one_flat_group() {
        let (a, b, c) = (row(1), row(5), row(3));
        let groups = group(&[&a, &b, &c], Order::Updated);
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].0, None);
        let numbers: Vec<u64> = groups[0].1.iter().map(|r| r.item.number).collect();
        assert_eq!(numbers, [5, 3, 1]);
    }
}
