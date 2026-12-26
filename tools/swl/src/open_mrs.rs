//! The forge's open MRs across the configured repos, grouped by change:
//! by the ticket ID in their branch (`SL-NNNN`), else by branch, the
//! lander's train MRs apart; and their listing's lines. `swl ls` lists those that no workspace holds.

use std::{cmp::Ordering, collections::BTreeMap};

use crate::{
    bump::{BUMP_BRANCH, COMMON_REPO},
    config::Config,
    experiment::RunningExperiments,
    forge::{PrInfo, PrReader},
    mr_ref::MrRef,
    style::{self, BOLD, DIM, OWNER, pad, paint},
    workspace_location::{ticket_in, ticket_spelling},
};

/// An open MR of a configured repo.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenMr {
    pub repo: String,
    pub info: PrInfo,
}

impl OpenMr {
    /// `repo#n`, for keys and comparisons.
    pub fn which(&self) -> String {
        format!("{}#{}", self.repo, self.info.number)
    }

    pub fn mr_ref(&self) -> MrRef {
        MrRef::new(&self.repo, self.info.number)
    }

    /// The branch of `swl bump`'s MRs.
    pub fn is_bump(&self) -> bool {
        self.info.head_ref == BUMP_BRANCH
    }

    /// The lander's train MR of its repo: from the repo's own train leg
    /// ([`crate::lander::train::branch`]), not another repo's.
    pub fn is_train(&self) -> bool {
        self.info.head_ref == crate::lander::train::branch(&self.repo)
    }
}

/// The open MRs of every configured repo, and the repos that could not be
/// read, with why.
#[derive(Debug, Default)]
pub struct Listing {
    pub mrs: Vec<OpenMr>,
    pub unread: Vec<(String, String)>,
}

/// Every open MR (drafts and every author's) of every repo of the config,
/// from the forge's list of open MRs. A repo that cannot be read is in
/// [`Listing::unread`], not an error.
pub fn list(config: &Config, reader: &dyn PrReader) -> Listing {
    let mut listing = Listing::default();
    for (repo, _) in config.repos() {
        match reader.open_prs(repo) {
            Ok(Some(prs)) => listing.mrs.extend(prs.into_iter().map(|info| OpenMr {
                repo: repo.to_string(),
                info,
            })),
            Ok(None) => listing
                .unread
                .push((repo.to_string(), reader.not_found().to_string())),
            Err(e) => listing.unread.push((repo.to_string(), format!("{e:#}"))),
        }
    }
    listing
}

/// What the MRs of one change share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GroupKey {
    /// The ticket ID in their branches, normalised (`sl-94`).
    Ticket(String),
    /// Their branch, without a ticket ID in it.
    Branch(String),
    /// The lander's train MRs ([`OpenMr::is_train`]), of every repo.
    Train,
}

impl GroupKey {
    pub fn of(mr: &OpenMr) -> Self {
        if mr.is_train() {
            return GroupKey::Train;
        }
        match ticket_in(mr.info.branch()) {
            Some(t) => GroupKey::Ticket(t),
            None => GroupKey::Branch(mr.info.branch().to_string()),
        }
    }
}

/// Tickets first, by number; then branches, by name; the train's last.
impl Ord for GroupKey {
    fn cmp(&self, other: &Self) -> Ordering {
        let number = |t: &str| {
            let n = t.rsplit('-').next().unwrap_or("").to_string();
            (n.len(), n)
        };
        match (self, other) {
            (GroupKey::Ticket(a), GroupKey::Ticket(b)) => number(a).cmp(&number(b)),
            (GroupKey::Ticket(_), GroupKey::Branch(_)) => Ordering::Less,
            (GroupKey::Branch(_), GroupKey::Ticket(_)) => Ordering::Greater,
            (GroupKey::Branch(a), GroupKey::Branch(b)) => a.cmp(b),
            (GroupKey::Train, GroupKey::Train) => Ordering::Equal,
            (GroupKey::Train, _) => Ordering::Greater,
            (_, GroupKey::Train) => Ordering::Less,
        }
    }
}

impl PartialOrd for GroupKey {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// The open MRs of one change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Group {
    pub key: GroupKey,
    /// By repo, then number.
    pub mrs: Vec<OpenMr>,
}

impl Group {
    /// The ticket ID as the first MR's branch spells it, upper-cased
    /// (`SL-0094`), the branch, or `swl-train` for the train MRs.
    pub fn label(&self) -> String {
        match &self.key {
            GroupKey::Branch(b) => b.clone(),
            GroupKey::Train => TRAIN_LABEL.to_string(),
            GroupKey::Ticket(t) => self
                .mrs
                .first()
                .and_then(|mr| ticket_spelling(mr.info.branch()))
                .unwrap_or_else(|| t.to_uppercase()),
        }
    }

    /// The MR to join the change from with `swl start --from`: the first of
    /// a repo in `consumers`, else common's (a change of common alone);
    /// with the other consumer MRs of the group.
    pub fn start_from<'a>(&'a self, consumers: &[String]) -> Option<(&'a OpenMr, Vec<&'a OpenMr>)> {
        let of_consumers: Vec<&OpenMr> = self
            .mrs
            .iter()
            .filter(|mr| consumers.contains(&mr.repo))
            .collect();
        if let Some((first, rest)) = of_consumers.split_first() {
            return Some((first, rest.to_vec()));
        }
        self.mrs
            .iter()
            .find(|mr| mr.repo == COMMON_REPO)
            .map(|mr| (mr, Vec::new()))
    }
}

/// The MRs grouped by [`GroupKey`], in its order.
pub fn groups(mrs: impl IntoIterator<Item = OpenMr>) -> Vec<Group> {
    let mut by_key: Vec<(GroupKey, Vec<OpenMr>)> = Vec::new();
    for mr in mrs {
        let key = GroupKey::of(&mr);
        match by_key.iter_mut().find(|(k, _)| *k == key) {
            Some((_, v)) => v.push(mr),
            None => by_key.push((key, vec![mr])),
        }
    }
    let mut out: Vec<Group> = by_key
        .into_iter()
        .map(|(key, mut mrs)| {
            mrs.sort_by(|a, b| (&a.repo, a.info.number).cmp(&(&b.repo, b.info.number)));
            Group { key, mrs }
        })
        .collect();
    out.sort_by(|a, b| a.key.cmp(&b.key));
    out
}

/// The open MRs that no workspace holds: no checkout of their repo is on
/// their branch, and no consumer's `swl.toml` in a workspace names them.
#[derive(Debug, Default)]
pub struct Held {
    /// The branches of the workspaces' checkouts, by repo.
    pub branches: BTreeMap<String, Vec<String>>,
    /// `repo#n` that the workspaces' `swl.toml` entries name.
    pub entries: Vec<String>,
}

impl Held {
    pub fn holds(&self, mr: &OpenMr) -> bool {
        self.branches
            .get(&mr.repo)
            .is_some_and(|bs| bs.iter().any(|b| b == mr.info.branch()))
            || self.entries.contains(&mr.which())
    }
}

/// The label of the train MRs' group.
const TRAIN_LABEL: &str = "swl-train";

/// The last line of the train MRs' group, in place of a next step: the
/// lander builds them and marks them merged as the train lands.
const TRAIN_LINE: &str = "the lander's merge train: no step, it marks them merged as it lands";

/// The `swl start --from` line of a group; for the train MRs, no step
/// ([`TRAIN_LINE`]). Common's MR of a running experiment that a consumer's
/// base locks is joined with its consumers, not as common alone
/// ([`RunningExperiments::locked_by_bases`]).
pub fn start_line(
    group: &Group,
    consumers: &Result<Vec<String>, String>,
    experiments: &RunningExperiments,
) -> String {
    if group.key == GroupKey::Train {
        return TRAIN_LINE.to_string();
    }
    let consumers = match consumers {
        Ok(c) => c,
        Err(e) => return format!("unknown which repos are consumers ({e})"),
    };
    match group.start_from(consumers) {
        Some((from, _))
            if from.repo == COMMON_REPO
                && !experiments.locked_by_bases(&from.info.head_ref).is_empty() =>
        {
            format!("swl start {}", from.mr_ref().link())
        }
        Some((from, _)) if from.repo == COMMON_REPO && !consumers.contains(&from.repo) => {
            format!(
                "swl start --from {} (only shared-repo MRs: common alone, as the consumer)",
                from.mr_ref().link()
            )
        }
        Some((from, others)) if others.is_empty() => {
            format!("swl start --from {}", from.mr_ref().link())
        }
        Some((from, others)) => format!(
            "swl start --from {} (also {})",
            from.mr_ref().link(),
            others
                .iter()
                .map(|m| m.mr_ref().link())
                .collect::<Vec<_>>()
                .join(", ")
        ),
        None => "only shared-repo MRs: no consumer MR to swl start --from".to_string(),
    }
}

/// An open MR's line in a listing.
pub(crate) struct MrLine<'a> {
    pub mr: &'a OpenMr,
    /// After the reference: `(bump)`, `(train)`, `(experiment …)`.
    pub note: Option<String>,
    /// Its next step waits for the owner.
    pub owner: bool,
}

/// The reference column of an MR's line: `<repo>#<n>[ <note>]`.
fn which(l: &MrLine) -> String {
    match &l.note {
        Some(note) => format!("{} {note}", l.mr.mr_ref().link()),
        None => l.mr.mr_ref().link(),
    }
}

/// The state column of an MR's line.
fn state(m: &OpenMr) -> &'static str {
    if m.info.do_not_land() {
        return "open (DO NOT LAND)";
    }
    match m.info.draft {
        true => "open (draft)",
        false => "open",
    }
}

/// The widths of the columns before the title, which every MR of a
/// listing shares, so that they stay aligned across the whole listing.
struct Columns {
    which_w: usize,
    state_w: usize,
    branch_w: usize,
}

impl Columns {
    fn of(items: &[MrLine]) -> Self {
        let widest = |w: &dyn Fn(&MrLine) -> usize| items.iter().map(w).max().unwrap_or(0);
        Self {
            which_w: widest(&|l| style::width(&which(l))),
            state_w: widest(&|l| style::width(state(l.mr))),
            branch_w: widest(&|l| style::width(l.mr.info.branch())),
        }
    }

    /// Where the title column starts.
    fn lead(&self) -> usize {
        4 + self.which_w + 2 + self.state_w + 2 + self.branch_w + 2
    }
}

/// One MR's lines, aligned on `cols`: `    <repo>#<n>[ <note>]  open
/// [(draft)]  <branch>  <title>`, ending with its URL where there is no
/// colour ([`MrRef::line_end`]). One that waits for the owner is in the
/// owner's colour with `colour`, else ends with `waits: owner` before the
/// URL. With `wrap_width`, a title too long for it wraps onto continuation
/// lines indented exactly under the title column (one column left free,
/// so that the terminal does not wrap a line); the suffixes follow the
/// title's last line.
fn mr_block(l: &MrLine, cols: &Columns, colour: bool, wrap_width: Option<usize>) -> Vec<String> {
    let which = which(l);
    let state = state(l.mr);
    let branch = l.mr.info.branch();
    let lead = cols.lead();
    let room = wrap_width.map(|w| w.saturating_sub(1 + lead));
    let mut lines: Vec<String> = wrapped(&l.mr.info.title, room)
        .into_iter()
        .enumerate()
        .map(|(i, title)| {
            let line = match i {
                0 => format!(
                    "    {which}{}  {state}{}  {branch}{}  {title}",
                    pad(cols.which_w, style::width(&which)),
                    pad(cols.state_w, style::width(state)),
                    pad(cols.branch_w, style::width(branch)),
                ),
                _ => format!("{}{title}", pad(lead, 0)),
            };
            line.trim_end().to_string()
        })
        .collect();
    let last = lines.last_mut().expect("a title has one line at least");
    if l.owner && !colour {
        last.push_str("  waits: owner");
    }
    last.push_str(&l.mr.mr_ref().line_end());
    match l.owner {
        true => lines.into_iter().map(|l| paint(OWNER, l)).collect(),
        false => lines,
    }
}

/// Each MR's lines ([`mr_block`]), one block per MR of `items`, in their
/// order, the columns before the title aligned across them all.
pub(crate) fn mr_blocks(
    items: &[MrLine],
    colour: bool,
    wrap_width: Option<usize>,
) -> Vec<Vec<String>> {
    let cols = Columns::of(items);
    items
        .iter()
        .map(|l| mr_block(l, &cols, colour, wrap_width))
        .collect()
}

/// `text` in lines of at most `room` characters ([`style::width`]), broken
/// at the last space that fits, else (a word longer than the room) at the
/// room itself; one line when it fits, or when `room` is `None` or none.
fn wrapped(text: &str, room: Option<usize>) -> Vec<String> {
    let Some(room) = room.filter(|room| *room > 0) else {
        return vec![text.to_string()];
    };
    let mut out = Vec::new();
    let mut rest: Vec<char> = text.trim().chars().collect();
    while rest.len() > room {
        let at = rest[..=room]
            .iter()
            .rposition(|c| *c == ' ')
            .filter(|at| *at > 0)
            .unwrap_or(room);
        out.push(rest[..at].iter().collect::<String>().trim_end().to_string());
        let next = rest[at..]
            .iter()
            .position(|c| *c != ' ')
            .map_or(rest.len(), |n| at + n);
        rest.drain(..next);
    }
    out.push(rest.into_iter().collect());
    out
}

/// The groups' lines: the group, then per MR its lines ([`mr_block`], the
/// title wrapped at `wrap_width` when there is one), marked `(bump)`,
/// `(train)` or `(experiment <input> of <consumer>)`, then the `swl start
/// --from` line ([`start_line`]).
pub(crate) fn lines(
    groups: &[Group],
    consumers: &Result<Vec<String>, String>,
    experiments: &RunningExperiments,
    wrap_width: Option<usize>,
) -> Vec<String> {
    let items: Vec<MrLine> = groups
        .iter()
        .flat_map(|g| &g.mrs)
        .map(|m| {
            let inputs = experiments.of_mr(&m.repo, &m.info.head_ref);
            let note = if m.is_bump() {
                Some("(bump)".to_string())
            } else if m.is_train() {
                Some("(train)".to_string())
            } else if !inputs.is_empty() {
                let inputs: Vec<String> = inputs.iter().map(ToString::to_string).collect();
                Some(format!("(experiment {})", inputs.join(", ")))
            } else {
                None
            };
            MrLine {
                mr: m,
                note,
                owner: false,
            }
        })
        .collect();
    let mut blocks = mr_blocks(&items, false, wrap_width).into_iter();
    let mut out = Vec::new();
    for g in groups {
        out.push(format!("  {}", paint(BOLD, g.label())));
        out.extend(blocks.by_ref().take(g.mrs.len()).flatten());
        out.push(paint(
            DIM,
            format!("    {}", start_line(g, consumers, experiments)),
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forge::PrState;

    fn mr(repo: &str, number: u64, branch: &str) -> OpenMr {
        OpenMr {
            repo: repo.to_string(),
            info: PrInfo {
                agit: None,
                number,
                state: PrState::Open,
                head_sha: "0".repeat(40),
                head_ref: branch.to_string(),
                title: "t".to_string(),
                draft: false,
                base_ref: Some("master".to_string()),
                head_repo: None,
                merge_base: None,
            },
        }
    }

    fn whiches(g: &Group) -> Vec<String> {
        g.mrs.iter().map(OpenMr::which).collect()
    }

    #[test]
    fn mrs_group_by_ticket_then_branch() {
        let gs = groups([
            mr("swan-lake", 3, "feature-x"),
            mr("swan-lake-common", 24, "SL-94-other"),
            mr("swan-lake", 12, "sl-0094-swl-ls"),
            mr("zwanenzang", 2, "feature-x"),
            mr("swan-lake", 13, "swl-bump-common"),
            mr("nixos-config", 4, "swl-bump-common"),
            mr("swan-lake", 20, "sl-102-x"),
        ]);
        let keys: Vec<String> = gs.iter().map(Group::label).collect();
        assert_eq!(
            keys,
            ["SL-0094", "SL-102", "feature-x", "swl-bump-common"],
            "{gs:?}"
        );
        assert_eq!(whiches(&gs[0]), ["swan-lake#12", "swan-lake-common#24"]);
        assert_eq!(whiches(&gs[2]), ["swan-lake#3", "zwanenzang#2"]);
        assert!(gs[3].mrs.iter().all(OpenMr::is_bump));
        assert!(!gs[2].mrs.iter().any(OpenMr::is_bump));
    }

    #[test]
    fn train_mrs_are_of_their_repos_own_leg_grouped_last_without_a_step() {
        let gs = groups([
            mr("swan-lake", 3, "swl-train/swan-lake"),
            mr("nixos-config", 4, "swl-train/nixos-config"),
            // Another repo's leg, or no repo's: not a train MR.
            mr("nixos-config", 5, "swl-train/swan-lake"),
            mr("swan-lake", 6, "swl-train/"),
            mr("swan-lake", 7, "sl-1-x"),
        ]);
        let labels: Vec<String> = gs.iter().map(Group::label).collect();
        assert_eq!(
            labels,
            ["SL-1", "swl-train/", "swl-train/swan-lake", "swl-train"],
            "{gs:?}"
        );
        assert_eq!(whiches(&gs[3]), ["nixos-config#4", "swan-lake#3"]);
        assert!(gs[3].mrs.iter().all(OpenMr::is_train));
        assert!(!gs[..3].iter().flat_map(|g| &g.mrs).any(OpenMr::is_train));
        let consumers = Ok(vec!["nixos-config".to_string(), "swan-lake".to_string()]);
        let none = RunningExperiments::default();
        assert_eq!(start_line(&gs[3], &consumers, &none), TRAIN_LINE);
        assert_eq!(
            start_line(&gs[2], &consumers, &none),
            format!("swl start --from {}", MrRef::new("nixos-config", 5).link())
        );
    }

    #[test]
    fn the_start_hint_is_a_consumer_mr_else_commons() {
        let consumers = ["nixos-config".to_string(), "swan-lake".to_string()];
        let g = &groups([
            mr("swan-lake-common", 24, "sl-94-x"),
            mr("swan-lake", 12, "sl-94-x"),
            mr("nixos-config", 4, "sl-94-y"),
        ])[0];
        let (from, others) = g.start_from(&consumers).unwrap();
        assert_eq!(from.which(), "nixos-config#4");
        assert_eq!(
            others.iter().map(|m| m.which()).collect::<Vec<_>>(),
            ["swan-lake#12"]
        );
        let common = &groups([mr("swan-lake-common", 24, "x"), mr("zwanenzang", 2, "x")])[0];
        assert_eq!(
            common.start_from(&consumers).unwrap().0.which(),
            "swan-lake-common#24"
        );
        let zw = &groups([mr("zwanenzang", 2, "x")])[0];
        assert!(zw.start_from(&consumers).is_none());
    }

    #[test]
    fn a_running_experiments_common_mr_is_joined_without_the_common_alone_note() {
        let consumers = Ok(vec!["swan-lake".to_string()]);
        let g = &groups([mr("swan-lake-common", 331, "bump-all")])[0];
        let link = MrRef::new("swan-lake-common", 331).link();
        let running =
            RunningExperiments::of_branch("bump-all", &[("swan-lake", "common-next", false)]);
        assert_eq!(
            start_line(g, &consumers, &running),
            format!("swl start {link}")
        );
        // Only starting, or another branch's: common alone, as before.
        let starting =
            RunningExperiments::of_branch("bump-all", &[("swan-lake", "common-next", true)]);
        let other = RunningExperiments::of_branch("sl-1-x", &[("swan-lake", "common-next", false)]);
        for running in [starting, other] {
            assert_eq!(
                start_line(g, &consumers, &running),
                format!(
                    "swl start --from {link} (only shared-repo MRs: common alone, as the consumer)"
                )
            );
        }
    }

    #[test]
    fn held_mrs_are_on_a_checked_out_branch_or_named_by_an_entry() {
        let mut held = Held::default();
        held.branches
            .entry("swan-lake".into())
            .or_default()
            .push("sl-0010-x".into());
        held.entries.push("swan-lake-common#7".into());
        assert!(held.holds(&mr("swan-lake", 4, "sl-0010-x")));
        assert!(!held.holds(&mr("swan-lake-common", 5, "sl-0010-x")));
        assert!(held.holds(&mr("swan-lake-common", 7, "other")));
        assert!(!held.holds(&mr("swan-lake", 8, "other")));
    }

    /// An MR line's item: `mr`, without a note, not waiting for the owner.
    fn item(mr: &OpenMr) -> MrLine<'_> {
        MrLine {
            mr,
            note: None,
            owner: false,
        }
    }

    /// swan-lake#4 with a long title, and a draft zwanenzang#12 whose
    /// columns are wider: the title column starts at 44.
    fn listing() -> (OpenMr, OpenMr) {
        let mut long = mr("swan-lake", 4, "sl-0010-x");
        long.info.title = "Wrap the MR titles of swl ls as a table column".to_string();
        let mut draft = mr("zwanenzang", 12, "feature-x");
        draft.info.draft = true;
        draft.info.title = "WIP: t".to_string();
        (long, draft)
    }

    #[test]
    fn a_long_title_wraps_under_the_title_column_at_the_width() {
        let (long, draft) = listing();
        let blocks = mr_blocks(&[item(&long), item(&draft)], false, Some(70));
        // 70 columns, one left free: 25 for the title after the 44 before
        // it; the columns aligned across the listing as without a width.
        assert_eq!(
            blocks,
            [
                vec![
                    "    swan-lake#4    open          sl-0010-x  Wrap the MR titles of swl"
                        .to_string(),
                    format!(
                        "{}ls as a table column{}",
                        " ".repeat(44),
                        long.mr_ref().line_end()
                    ),
                ],
                vec![format!(
                    "    zwanenzang#12  open (draft)  feature-x  WIP: t{}",
                    draft.mr_ref().line_end()
                )],
            ]
        );
        assert!(blocks[0][0].chars().count() < 70);
    }

    #[test]
    fn without_a_width_or_room_a_title_stays_on_one_line() {
        let (long, draft) = listing();
        let one_line = vec![format!(
            "    swan-lake#4    open          sl-0010-x  Wrap the MR titles of swl ls as a table \
             column{}",
            long.mr_ref().line_end()
        )];
        let items = [item(&long), item(&draft)];
        assert_eq!(mr_blocks(&items, false, None)[0], one_line);
        // Narrower than the columns before the title: no room to wrap in.
        assert_eq!(mr_blocks(&items, false, Some(40))[0], one_line);
    }

    #[test]
    fn the_suffixes_follow_the_titles_last_line() {
        let (long, draft) = listing();
        let owner = || MrLine {
            owner: true,
            ..item(&long)
        };
        let plain = |lines: &[String]| -> Vec<String> {
            lines
                .iter()
                .map(|l| anstream::adapter::strip_str(l).to_string())
                .collect()
        };
        // Without colour, `waits: owner` then the URL end the last line.
        let blocks = mr_blocks(&[owner(), item(&draft)], false, Some(70));
        assert_eq!(
            plain(&blocks[0]),
            [
                "    swan-lake#4    open          sl-0010-x  Wrap the MR titles of swl".to_string(),
                format!(
                    "{}ls as a table column  waits: owner{}",
                    " ".repeat(44),
                    long.mr_ref().line_end()
                ),
            ]
        );
        // With colour, each line in the owner's colour, and no `waits:
        // owner`.
        let blocks = mr_blocks(&[owner(), item(&draft)], true, Some(70));
        assert!(
            blocks[0]
                .iter()
                .all(|l| *l == paint(OWNER, plain(std::slice::from_ref(l))[0].clone())),
            "{blocks:?}"
        );
        assert_eq!(
            plain(&blocks[0])[1],
            format!(
                "{}ls as a table column{}",
                " ".repeat(44),
                long.mr_ref().line_end()
            )
        );
    }

    #[test]
    fn a_wrapped_mr_keeps_its_link_and_indents_by_its_visible_width() {
        let (long, draft) = listing();
        // A note with a link: its escapes take no column.
        let linked = MrLine {
            note: Some(style::hyperlink("https://example.org/x", "(x)")),
            ..item(&long)
        };
        let blocks = mr_blocks(&[linked, item(&draft)], false, Some(70));
        // `swan-lake#4 (x)` is 15 wide: the title column starts at 46,
        // with 23 columns of room.
        assert!(
            blocks[0][0].contains("\x1b]8;;https://example.org/x\x1b\\"),
            "{blocks:?}"
        );
        assert_eq!(
            style::width(&blocks[0][0]),
            46 + "Wrap the MR titles of".len()
        );
        assert_eq!(
            blocks[0][1..],
            [
                format!("{}swl ls as a table", " ".repeat(46)),
                format!("{}column{}", " ".repeat(46), long.mr_ref().line_end()),
            ]
        );
    }

    #[test]
    fn a_title_breaks_at_the_last_space_that_fits_else_at_the_room() {
        assert_eq!(wrapped("aaa bbb ccc", Some(7)), ["aaa bbb", "ccc"]);
        assert_eq!(wrapped("aaa  bbb   ccc", Some(4)), ["aaa", "bbb", "ccc"]);
        // A word longer than the room: cut at it, so that the wrap moves on.
        assert_eq!(
            wrapped("abcdefghij kl", Some(4)),
            ["abcd", "efgh", "ij", "kl"]
        );
        assert_eq!(wrapped("fits", Some(4)), ["fits"]);
        assert_eq!(wrapped("no room", Some(0)), ["no room"]);
        assert_eq!(wrapped("no width", None), ["no width"]);
    }
}
