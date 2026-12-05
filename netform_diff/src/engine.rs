use std::collections::{HashMap, VecDeque};

use crate::flatten::MAX_NESTING_DEPTH;
use crate::model::{
    ComparisonLine, ComparisonView, DiffError, DiffLine, DiffOptions, DiffStats, Edit, EditAnchor,
    OrderPolicy,
};

/// the path length of a block header whose children `flatten` leaves out.
const CUT_HEADER_DEPTH: usize = MAX_NESTING_DEPTH - 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Op {
    Equal,
    Delete,
    Insert,
}

#[derive(Debug, Clone)]
struct Segment {
    lines: Vec<ComparisonLine>,
    segment_key: u64,
    is_block: bool,
}

#[derive(Debug, Default)]
pub(crate) struct DiffComputation {
    pub edits: Vec<Edit>,
    pub fallback_contexts: Vec<netform_ir::Path>,
    /// the left siblings paired with one of several candidates that share their key and differ.
    pub guessed_pairs: Vec<netform_ir::Path>,
    /// the header paths of each left and right block at the flatten depth limit paired as siblings.
    pub cut_pairs: Vec<(netform_ir::Path, netform_ir::Path)>,
}

/// what a diff records besides its edits.
#[derive(Debug, Default)]
struct Notes {
    fallback_contexts: Vec<netform_ir::Path>,
    guessed_pairs: Vec<netform_ir::Path>,
    cut_pairs: Vec<(netform_ir::Path, netform_ir::Path)>,
}

static TOP: netform_ir::Path = netform_ir::Path(Vec::new());

/// the node whose children are being diffed, by its path on each side.
#[derive(Debug, Clone, Copy)]
struct Level<'a> {
    left: &'a netform_ir::Path,
    right: &'a netform_ir::Path,
}

impl<'a> Level<'a> {
    fn top() -> Level<'static> {
        Level {
            left: &TOP,
            right: &TOP,
        }
    }

    fn under(left: &'a ComparisonLine, right: &'a ComparisonLine) -> Self {
        Self {
            left: &left.path,
            right: &right.path,
        }
    }

    /// the left-side path an insert starting with `first` goes under, or `None` when `first`
    /// sits inside an inserted block instead.
    fn context(&self, first: &DiffLine) -> Option<netform_ir::Path> {
        (crate::util::parent_path(&first.path) == *self.right).then(|| self.left.clone())
    }
}

pub(crate) fn diff_views(
    a: &ComparisonView,
    b: &ComparisonView,
    options: &DiffOptions,
) -> Result<DiffComputation, DiffError> {
    let mut edits = Vec::new();
    let mut notes = Notes::default();
    let top = Level::top();
    if options.policy_for_path(top.left) == OrderPolicy::Unordered {
        diff_unordered_root(&a.lines, &b.lines, options, &mut edits, &mut notes)?;
    } else {
        diff_segment_level(&a.lines, &b.lines, top, options, &mut edits, &mut notes)?;
    }
    Ok(DiffComputation {
        edits,
        fallback_contexts: notes.fallback_contexts,
        guessed_pairs: notes.guessed_pairs,
        cut_pairs: notes.cut_pairs,
    })
}

/// diffs an unordered top level as nested unordered levels are diffed.
fn diff_unordered_root(
    a_lines: &[ComparisonLine],
    b_lines: &[ComparisonLine],
    options: &DiffOptions,
    edits: &mut Vec<Edit>,
    notes: &mut Notes,
) -> Result<(), DiffError> {
    let mut chunked = diff_sibling_multiset(
        segment_at(a_lines, 0),
        segment_at(b_lines, 0),
        OrderPolicy::Unordered,
        Level::top(),
        options,
        edits,
        notes,
    )?;
    edits.append(&mut chunked);
    Ok(())
}

/// structure-aware sibling matching among the children of `level`.
///
/// segments the lines by their path component at `level`'s depth, aligns
/// segments with Myers, and recurses into each matched block under that block's
/// own order policy. one policy, resolved from `level`'s left path, governs the whole
/// level; an `ordered` level records the siblings its fallback flush pairs.
fn diff_segment_level(
    a_lines: &[ComparisonLine],
    b_lines: &[ComparisonLine],
    level: Level<'_>,
    options: &DiffOptions,
    edits: &mut Vec<Edit>,
    notes: &mut Notes,
) -> Result<(), DiffError> {
    let depth = level.left.0.len();
    let level_policy = options.policy_for_path(level.left);
    let a_segments = segment_at(a_lines, depth);
    let b_segments = segment_at(b_lines, depth);

    let (ops, guessed) = align_segments(&a_segments, &b_segments, level_policy)?;
    notes.guessed_pairs.extend(
        guessed
            .into_iter()
            .map(|left| a_segments[left].lines[0].path.clone()),
    );

    let a_count = a_segments.len();
    let b_count = b_segments.len();
    let ordered = level_policy == OrderPolicy::Ordered;
    let mut a_iter = a_segments.into_iter();
    let mut b_iter = b_segments.into_iter();
    let mut pending_deleted: Vec<Segment> = Vec::new();
    let mut pending_inserted: Vec<Segment> = Vec::new();

    for op in ops {
        match op {
            Op::Equal => {
                // deferred so the multiset diff sees the deleted and inserted lines together.
                if ordered {
                    let policy =
                        flush_policy(level_policy, &pending_deleted, &pending_inserted, options);
                    flush_replaced_segments(
                        &mut pending_deleted,
                        &mut pending_inserted,
                        Flush { policy, ordered },
                        level,
                        options,
                        edits,
                        notes,
                    )?;
                }

                let left = a_iter.next().ok_or(DiffError::EditScriptInconsistency {
                    op: "Equal",
                    side: "left",
                    a_count,
                    b_count,
                })?;
                let right = b_iter.next().ok_or(DiffError::EditScriptInconsistency {
                    op: "Equal",
                    side: "right",
                    a_count,
                    b_count,
                })?;
                diff_matched_segment(&left, &right, options, edits, notes)?;
            }
            Op::Delete => {
                pending_deleted.push(a_iter.next().ok_or(DiffError::EditScriptInconsistency {
                    op: "Delete",
                    side: "left",
                    a_count,
                    b_count,
                })?);
            }
            Op::Insert => {
                pending_inserted.push(b_iter.next().ok_or(DiffError::EditScriptInconsistency {
                    op: "Insert",
                    side: "right",
                    a_count,
                    b_count,
                })?);
            }
        }
    }

    let policy = flush_policy(level_policy, &pending_deleted, &pending_inserted, options);
    flush_replaced_segments(
        &mut pending_deleted,
        &mut pending_inserted,
        Flush { policy, ordered },
        level,
        options,
        edits,
        notes,
    )
}

/// aligns siblings: under `ordered` by `pair_in_order`, otherwise by key, re-pairing
/// each run of same-key matches identical siblings first.
///
/// also returns the left index of each pair that is a guess: under `ordered`, a pair on key
/// whose key repeats on either side of its gap; otherwise, a pair of differing siblings
/// where the candidates of either side's gap share its key and differ.
fn align_segments(
    a: &[Segment],
    b: &[Segment],
    policy: OrderPolicy,
) -> Result<(Vec<Op>, Vec<usize>), DiffError> {
    if policy == OrderPolicy::Ordered {
        let (pairs, guessed) = pair_in_order(a, b)?;
        return Ok((ops_from_pairs(a.len(), b.len(), &pairs), guessed));
    }
    let keys = |segments: &[Segment]| {
        segments
            .iter()
            .map(|segment| segment.segment_key)
            .collect::<Vec<_>>()
    };
    let matches = matched_pairs(&compute_ops(&keys(a), &keys(b))?);

    let mut pairs = Vec::with_capacity(matches.len());
    let mut guessed = Vec::new();
    let mut start = 0;
    while start < matches.len() {
        let key = a[matches[start].0].segment_key;
        let end = matches[start..]
            .iter()
            .position(|&(left, _)| a[left].segment_key != key)
            .map_or(matches.len(), |offset| start + offset);
        let (a_from, b_from) = pairs
            .last()
            .map_or((0, 0), |&(left, right)| (left + 1, right + 1));
        let (a_to, b_to) = matches.get(end).copied().unwrap_or((a.len(), b.len()));
        let with_key = |segments: &[Segment], range: std::ops::Range<usize>| {
            range
                .filter(|&index| segments[index].segment_key == key)
                .collect::<Vec<_>>()
        };
        pairs.extend(pair_identical_first(
            a,
            b,
            &with_key(a, a_from..a_to),
            &with_key(b, b_from..b_to),
            &mut guessed,
        )?);
        start = end;
    }
    Ok((ops_from_pairs(a.len(), b.len(), &pairs), guessed))
}

/// the left index of each pair that is a guess.
type Guessed = Vec<usize>;

/// pairs the siblings of an `ordered` level: identical siblings first, in order, then,
/// in each gap between two such pairs, the remaining siblings that share a key, in order.
///
/// ties between equally good pairings are broken by argument order, so the side whose
/// lines, then identities, sort first is always passed first: the pairs do not depend on
/// which file comes first.
fn pair_in_order(
    a: &[Segment],
    b: &[Segment],
) -> Result<(Vec<(usize, usize)>, Guessed), DiffError> {
    fn text(segments: &[Segment]) -> impl Iterator<Item = (usize, &str)> {
        segments
            .iter()
            .flat_map(|segment| &segment.lines)
            .map(|line| (line.path.0.len(), line.normalized.as_str()))
    }
    let identities = |segments: &[Segment]| {
        segments
            .iter()
            .map(|segment| {
                let mut hasher = xxhash_rust::xxh3::Xxh3Default::new();
                hasher.update(&segment.segment_key.to_le_bytes());
                hasher.update(&segment_fingerprint(segment).to_le_bytes());
                hasher.digest()
            })
            .collect::<Vec<_>>()
    };
    let (a_ids, b_ids) = (identities(a), identities(b));
    let pairs = if text(a).cmp(text(b)).then_with(|| a_ids.cmp(&b_ids)).is_gt() {
        pair_identical_then_keyed(b, a, &b_ids, &a_ids)?
            .into_iter()
            .map(|(right, left)| (left, right))
            .collect()
    } else {
        pair_identical_then_keyed(a, b, &a_ids, &b_ids)?
    };
    let guessed = guessed_key_pairs(a, b, &pairs, &a_ids, &b_ids);
    Ok((pairs, guessed))
}

/// the left index of each pair on key in `pairs` whose key occurs more than once among the
/// siblings of its gap, the siblings between the identical pairs around it, on either side.
fn guessed_key_pairs(
    a: &[Segment],
    b: &[Segment],
    pairs: &[(usize, usize)],
    a_ids: &[u64],
    b_ids: &[u64],
) -> Vec<usize> {
    let counts = |segments: &[Segment]| {
        let mut counts: HashMap<u64, usize> = HashMap::new();
        for segment in segments {
            *counts.entry(segment.segment_key).or_default() += 1;
        }
        counts
    };
    let mut guessed = Vec::new();
    let mut gap: Vec<usize> = Vec::new();
    let mut from = (0, 0);
    for (i, j) in pairs
        .iter()
        .copied()
        .chain(std::iter::once((a.len(), b.len())))
    {
        let closes = a_ids.get(i).zip(b_ids.get(j)).is_none_or(|(x, y)| x == y);
        if !closes {
            gap.push(i);
            continue;
        }
        if !gap.is_empty() {
            let (left, right) = (counts(&a[from.0..i]), counts(&b[from.1..j]));
            guessed.extend(gap.drain(..).filter(|&left_index| {
                let key = a[left_index].segment_key;
                left[&key] > 1 || right.get(&key).is_some_and(|&count| count > 1)
            }));
        }
        from = (i + 1, j + 1);
    }
    guessed
}

/// the pairing `pair_in_order` takes: of the in-order pairings of `a` and `b`, the one with
/// the most identical pairs, then the most pairs on key between them, then the most lines in
/// identical pairs. among pairings that tie on all three, it takes, from the first siblings
/// on, a pair where it can, else skips a sibling of `a` before one of `b`.
///
/// every pairing it can take is a longest identical pairing plus pairs on key, so an
/// identical pair that all longest identical pairings share is in it. the level splits at
/// those pairs into segments that `pair_segment` searches one at a time: the score adds up
/// over them, and so does the order of the choices that break a tie.
fn pair_identical_then_keyed(
    a: &[Segment],
    b: &[Segment],
    a_ids: &[u64],
    b_ids: &[u64],
) -> Result<Vec<(usize, usize)>, DiffError> {
    // a sibling whose key the other side lacks can never pair.
    let keyed = |side: &[Segment], other: &[Segment]| -> Vec<usize> {
        let other = other
            .iter()
            .map(|segment| segment.segment_key)
            .collect::<std::collections::HashSet<_>>();
        (0..side.len())
            .filter(|&index| other.contains(&side[index].segment_key))
            .collect()
    };
    let (a_index, b_index) = (keyed(a, b), keyed(b, a));
    let partnered = |index: &[usize], ids: &[u64], other: &[u64]| -> Vec<usize> {
        let other = other.iter().collect::<std::collections::HashSet<_>>();
        (0..index.len())
            .filter(|&at| other.contains(&ids[index[at]]))
            .collect()
    };
    let (a_partnered, b_partnered) = (
        partnered(&a_index, a_ids, b_ids),
        partnered(&b_index, b_ids, a_ids),
    );

    // the shared identical pairs are found on the siblings that have an identical partner.
    // where that is every sibling, the search for them covers the band `pair_segment` would,
    // so the level is searched whole.
    let forced = if a_partnered.len() < a_index.len() || b_partnered.len() < b_index.len() {
        let same = |index: &[usize], ids: &[u64], at: &[usize]| {
            at.iter().map(|&p| ids[index[p]]).collect::<Vec<_>>()
        };
        forced_pairs(
            &same(&a_index, a_ids, &a_partnered),
            &same(&b_index, b_ids, &b_partnered),
        )
        .into_iter()
        .map(|(x, y)| (a_partnered[x], b_partnered[y]))
        .collect()
    } else {
        Vec::new()
    };

    let mut pairs = Vec::with_capacity(a_index.len().min(b_index.len()));
    let (mut a_from, mut b_from) = (0, 0);
    for (x, y) in forced
        .into_iter()
        .chain(std::iter::once((a_index.len(), b_index.len())))
    {
        pairs.extend(pair_segment(
            a,
            b,
            &a_index[a_from..x],
            &b_index[b_from..y],
            a_ids,
            b_ids,
        ));
        if let (Some(&left), Some(&right)) = (a_index.get(x), b_index.get(y)) {
            pairs.push((left, right));
        }
        (a_from, b_from) = (x + 1, y + 1);
    }
    Ok(pairs)
}

/// the search of `pair_identical_then_keyed` over the siblings `a_index` and `b_index` name,
/// in order.
///
/// a pairing it can take keeps as many pairs as a longest identical pairing, or, where no
/// sibling has an identical partner, as a longest pairing on key, so it never strays from
/// the diagonal further than that pairing's edits allow: the search covers that band of
/// diagonals only, in time and memory proportional to its cells, two bits each.
fn pair_segment(
    a: &[Segment],
    b: &[Segment],
    a_index: &[usize],
    b_index: &[usize],
    a_ids: &[u64],
    b_ids: &[u64],
) -> Vec<(usize, usize)> {
    const PAIR: u8 = 0;
    const SKIP_LEFT: u8 = 1;
    const SKIP_RIGHT: u8 = 2;
    const IDENTICAL: u128 = 1 << 96;
    const KEYED: u128 = 1 << 64;

    // the search runs from the last siblings to the first, so reading its choices back
    // starts at the first.
    let a_index = a_index.iter().rev().copied().collect::<Vec<_>>();
    let b_index = b_index.iter().rev().copied().collect::<Vec<_>>();
    let a_keys = a_index
        .iter()
        .map(|&i| a[i].segment_key)
        .collect::<Vec<_>>();
    let b_keys = b_index
        .iter()
        .map(|&j| b[j].segment_key)
        .collect::<Vec<_>>();
    let a_same = a_index.iter().map(|&i| a_ids[i]).collect::<Vec<_>>();
    let b_same = b_index.iter().map(|&j| b_ids[j]).collect::<Vec<_>>();
    let a_lines = a_index
        .iter()
        .map(|&i| a[i].lines.len() as u128)
        .collect::<Vec<_>>();
    let (n, m) = (a_index.len(), b_index.len());

    let paired = match common_len(&a_same, &b_same) {
        0 => common_len(&a_keys, &b_keys),
        identical => identical,
    };
    if paired == 0 {
        return Vec::new();
    }
    let (above, below) = (n - paired, m - paired);
    let width = above + below + 1;
    let stride = width.div_ceil(4);
    let mut moves = vec![0u8; (n + 1) * stride];
    let mut steps = vec![PAIR; stride * 4];
    // a row's cell `c` is at `c + 1`, and scores are kept one above their count, so the 0 in
    // the cells either side of the band never beats a cell inside it.
    let mut previous = vec![0u128; width + 2];
    let mut current = vec![0u128; width + 2];
    for i in 0..=n {
        let (first, last) = (i.saturating_sub(above), m.min(i + below));
        let mut j = first;
        current[first + above - i] = 0;
        if i == 0 {
            current[above + 1] = 1;
            j = 1;
        } else if first == 0 {
            current[above - i + 1] = previous[above - i + 2];
            steps[above - i] = SKIP_LEFT;
            j = 1;
        }
        if i > 0 {
            let (key, same, lines) = (a_keys[i - 1], a_same[i - 1], a_lines[i - 1]);
            let mut left = current[j + above - i];
            while j <= last {
                let cell = j + above - i;
                let (mut best, mut step) = (0, PAIR);
                if key == b_keys[j - 1] {
                    best = previous[cell + 1]
                        + if same == b_same[j - 1] {
                            IDENTICAL + lines
                        } else {
                            KEYED
                        };
                }
                if previous[cell + 2] > best {
                    (best, step) = (previous[cell + 2], SKIP_LEFT);
                }
                if left > best {
                    (best, step) = (left, SKIP_RIGHT);
                }
                left = best;
                current[cell + 1] = best;
                steps[cell] = step;
                j += 1;
            }
        } else {
            while j <= last {
                current[j + above + 1] = current[j + above];
                steps[j + above] = SKIP_RIGHT;
                j += 1;
            }
        }
        for (byte, four) in moves[i * stride..(i + 1) * stride]
            .iter_mut()
            .zip(steps.as_chunks::<4>().0)
        {
            *byte = four[0] | four[1] << 2 | four[2] << 4 | four[3] << 6;
        }
        std::mem::swap(&mut previous, &mut current);
    }

    let mut pairs = Vec::with_capacity(n.min(m));
    let (mut i, mut j) = (n, m);
    while i > 0 || j > 0 {
        let cell = j + above - i;
        match moves[i * stride + cell / 4] >> (cell % 4 * 2) & 3 {
            PAIR => {
                pairs.push((a_index[i - 1], b_index[j - 1]));
                (i, j) = (i - 1, j - 1);
            }
            SKIP_LEFT => i -= 1,
            _ => j -= 1,
        }
    }
    pairs
}

/// the pairs `(i, j)` with `a[i] == b[j]` that every longest common subsequence of `a` and
/// `b` takes: those that both the lowest and the highest longest path take, since every
/// other longest path runs between those two. both are read back from one search over the
/// band of diagonals a longest path keeps to, two bits a cell.
fn forced_pairs(a: &[u64], b: &[u64]) -> Vec<(usize, usize)> {
    const UP: u8 = 1;
    const LEFT: u8 = 2;

    let (n, m) = (a.len(), b.len());
    let common = common_len(a, b);
    if common == 0 {
        return Vec::new();
    }
    let (above, below) = (n - common, m - common);
    let width = above + below + 1;
    let stride = width.div_ceil(4);
    let mut moves = vec![0u8; (n + 1) * stride];
    let mut steps = vec![0u8; stride * 4];
    // laid out as in `pair_segment`: lengths are kept one above their count, and a cell's
    // bits say which of the cells above and to its left reach its length.
    let mut previous = vec![0u32; width + 2];
    let mut current = vec![0u32; width + 2];
    for i in 0..=n {
        let (first, last) = (i.saturating_sub(above), m.min(i + below));
        let mut j = first;
        current[first + above - i] = 0;
        if i == 0 {
            current[above + 1] = 1;
            j = 1;
        } else if first == 0 {
            current[above - i + 1] = previous[above - i + 2];
            steps[above - i] = UP;
            j = 1;
        }
        if i > 0 {
            let item = a[i - 1];
            let mut left = current[j + above - i];
            while j <= last {
                let cell = j + above - i;
                let up = previous[cell + 2];
                let mut best = up.max(left);
                if item == b[j - 1] {
                    best = best.max(previous[cell + 1] + 1);
                }
                steps[cell] = (u8::from(up == best) * UP) | (u8::from(left == best) * LEFT);
                left = best;
                current[cell + 1] = best;
                j += 1;
            }
        } else {
            while j <= last {
                current[j + above + 1] = current[j + above];
                steps[j + above] = LEFT;
                j += 1;
            }
        }
        for (byte, four) in moves[i * stride..(i + 1) * stride]
            .iter_mut()
            .zip(steps.as_chunks::<4>().0)
        {
            *byte = four[0] | four[1] << 2 | four[2] << 4 | four[3] << 6;
        }
        std::mem::swap(&mut previous, &mut current);
    }

    // read back from the end, the highest path steps up where it can, then diagonally, and
    // the lowest steps left first.
    let path = |first: u8, second: u8| {
        let mut pairs = Vec::with_capacity(common);
        let (mut i, mut j) = (n, m);
        while i > 0 || j > 0 {
            let cell = j + above - i;
            let bits = moves[i * stride + cell / 4] >> (cell % 4 * 2) & 3;
            let step = if bits & first != 0 {
                first
            } else if i > 0 && j > 0 && a[i - 1] == b[j - 1] {
                pairs.push((i - 1, j - 1));
                (i, j) = (i - 1, j - 1);
                continue;
            } else {
                second
            };
            if step == UP {
                i -= 1;
            } else {
                j -= 1;
            }
        }
        pairs.reverse();
        pairs
    };
    let (lowest, highest) = (path(LEFT, UP), path(UP, LEFT));
    let mut highest = highest.into_iter().peekable();
    let mut forced = Vec::new();
    for pair in lowest {
        while highest.next_if(|&other| other < pair).is_some() {}
        if highest.next_if_eq(&pair).is_some() {
            forced.push(pair);
        }
    }
    forced
}

/// the length of a longest common subsequence of `a` and `b`: Myers' forward pass over only
/// the items found on both sides, in memory linear in their length.
fn common_len(a: &[u64], b: &[u64]) -> usize {
    let shared = |side: &[u64], other: &[u64]| {
        let other = other.iter().collect::<std::collections::HashSet<_>>();
        side.iter()
            .copied()
            .filter(|item| other.contains(item))
            .collect::<Vec<_>>()
    };
    let (a, b) = (shared(a, b), shared(b, a));
    if a.is_empty() || b.is_empty() {
        return 0;
    }
    let (n, m) = (a.len() as isize, b.len() as isize);
    let offset = n + m + 1;
    let mut v = vec![0isize; (2 * (n + m) + 3) as usize];
    for d in 0..=n + m {
        let mut k = -d;
        while k <= d {
            let idx = (k + offset) as usize;
            let mut x = if k == -d || (k != d && v[idx - 1] < v[idx + 1]) {
                v[idx + 1]
            } else {
                v[idx - 1] + 1
            };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[idx] = x;
            if x >= n && y >= m {
                return ((n + m - d) / 2) as usize;
            }
            k += 2;
        }
    }
    0
}

/// the (left, right) index of every segment pair `ops` matches.
fn matched_pairs(ops: &[Op]) -> Vec<(usize, usize)> {
    let (mut left, mut right) = (0, 0);
    let mut pairs = Vec::new();
    for op in ops {
        match op {
            Op::Equal => {
                pairs.push((left, right));
                left += 1;
                right += 1;
            }
            Op::Delete => left += 1,
            Op::Insert => right += 1,
        }
    }
    pairs
}

/// pairs identical siblings first, then the rest by position between those pairs, adding to
/// `guessed` the left sibling of each such pair whose gap holds differing siblings on either
/// side: all of them share a key, so the position picked one of several candidates.
fn pair_identical_first(
    a: &[Segment],
    b: &[Segment],
    left: &[usize],
    right: &[usize],
    guessed: &mut Vec<usize>,
) -> Result<Vec<(usize, usize)>, DiffError> {
    let fingerprints = |segments: &[Segment], indices: &[usize]| {
        indices
            .iter()
            .map(|&index| segment_fingerprint(&segments[index]))
            .collect::<Vec<_>>()
    };
    let (a_prints, b_prints) = (fingerprints(a, left), fingerprints(b, right));
    let ops = compute_ops(&a_prints, &b_prints)?;

    let mut pairs = Vec::new();
    let (mut gap_left, mut gap_right) = (Vec::new(), Vec::new());
    let mut close_gap =
        |pairs: &mut Vec<(usize, usize)>, gap_left: &mut Vec<usize>, gap_right: &mut Vec<usize>| {
            let differ = |gap: &[usize], prints: &[u64]| {
                gap.windows(2)
                    .any(|pair| prints[pair[0]] != prints[pair[1]])
            };
            if differ(gap_left, &a_prints) || differ(gap_right, &b_prints) {
                guessed.extend(gap_left.iter().take(gap_right.len()).map(|&at| left[at]));
            }
            pairs.extend(
                gap_left
                    .drain(..)
                    .zip(gap_right.drain(..))
                    .map(|(x, y)| (left[x], right[y])),
            );
        };
    let (mut i, mut j) = (0, 0);
    for op in ops {
        match op {
            Op::Equal => {
                close_gap(&mut pairs, &mut gap_left, &mut gap_right);
                pairs.push((left[i], right[j]));
                i += 1;
                j += 1;
            }
            Op::Delete => {
                gap_left.push(i);
                i += 1;
            }
            Op::Insert => {
                gap_right.push(j);
                j += 1;
            }
        }
    }
    close_gap(&mut pairs, &mut gap_left, &mut gap_right);
    Ok(pairs)
}

/// hashes a segment's lines in order, so equal fingerprints mean identical siblings.
fn segment_fingerprint(segment: &Segment) -> u64 {
    let mut hasher = xxhash_rust::xxh3::Xxh3Default::new();
    for line in &segment.lines {
        hasher.update(&line.path.0.len().to_le_bytes());
        hasher.update(line.normalized.as_bytes());
    }
    hasher.digest()
}

/// the edit script that matches exactly `pairs`, given in increasing order on both sides.
fn ops_from_pairs(a_len: usize, b_len: usize, pairs: &[(usize, usize)]) -> Vec<Op> {
    let mut ops = Vec::with_capacity(a_len + b_len);
    let (mut i, mut j) = (0, 0);
    for &(left, right) in pairs {
        ops.extend(std::iter::repeat_n(Op::Delete, left - i));
        ops.extend(std::iter::repeat_n(Op::Insert, right - j));
        ops.push(Op::Equal);
        (i, j) = (left + 1, right + 1);
    }
    ops.extend(std::iter::repeat_n(Op::Delete, a_len - i));
    ops.extend(std::iter::repeat_n(Op::Insert, b_len - j));
    ops
}

/// emits edits for two segments matched as the same sibling.
///
/// two matched blocks compare their headers and diff their children under the
/// policy for this block's path; any other pairing compares the segments' lines
/// pairwise.
fn diff_matched_segment(
    left: &Segment,
    right: &Segment,
    options: &DiffOptions,
    edits: &mut Vec<Edit>,
    notes: &mut Notes,
) -> Result<(), DiffError> {
    let (left_header, right_header) = (&left.lines[0], &right.lines[0]);
    if left_header.path.0.len() == CUT_HEADER_DEPTH {
        notes
            .cut_pairs
            .push((left_header.path.clone(), right_header.path.clone()));
    }
    diff_matched_contents(left, right, options, edits, notes)
}

fn diff_matched_contents(
    left: &Segment,
    right: &Segment,
    options: &DiffOptions,
    edits: &mut Vec<Edit>,
    notes: &mut Notes,
) -> Result<(), DiffError> {
    let level = Level::under(&left.lines[0], &right.lines[0]);
    if !(left.is_block && right.is_block) {
        edits.extend(diff_matched_lines(&left.lines, &right.lines, level));
        return Ok(());
    }

    let left_header = &left.lines[0];
    let right_header = &right.lines[0];
    // headers can share a lossy key but differ in text; surface that as a Replace.
    if left_header.normalized != right_header.normalized {
        let old_line = to_diff_line(left_header);
        let new_line = to_diff_line(right_header);
        edits.push(Edit::Replace {
            old_at_key: Some(old_line.occurrence_key),
            new_at_key: Some(new_line.occurrence_key),
            left_anchor: Some(to_anchor(&old_line)),
            right_anchor: Some(to_anchor(&new_line)),
            old_lines: vec![old_line],
            new_lines: vec![new_line],
        });
    }

    let left_children = &left.lines[1..];
    let right_children = &right.lines[1..];

    match options.policy_for_path(&left_header.path) {
        OrderPolicy::Ordered => {
            diff_segment_level(left_children, right_children, level, options, edits, notes)?
        }
        policy => {
            let depth = left_header.path.0.len();
            let mut chunked = diff_sibling_multiset(
                segment_at(left_children, depth),
                segment_at(right_children, depth),
                policy,
                level,
                options,
                edits,
                notes,
            )?;
            edits.append(&mut chunked);
        }
    }

    Ok(())
}

/// diffs two sets of siblings without regard to their order.
///
/// blocks sharing a header identity are paired and diffed like matched
/// segments; the chunked edits for leaves and unpaired blocks are returned.
/// unless the policy is `Ordered`, a block also pairs with a leaf of its header
/// identity; under `Unordered` an unpaired block is reported whole rather than
/// line by line.
fn diff_sibling_multiset(
    deleted: Vec<Segment>,
    inserted: Vec<Segment>,
    policy: OrderPolicy,
    level: Level<'_>,
    options: &DiffOptions,
    edits: &mut Vec<Edit>,
    notes: &mut Notes,
) -> Result<Vec<Edit>, DiffError> {
    let unordered = policy == OrderPolicy::Unordered;
    let (mut pairs, deleted, inserted) =
        pair_blocks(deleted, inserted, policy, &mut notes.guessed_pairs);
    let (deleted, inserted) = if policy == OrderPolicy::Ordered {
        (deleted, inserted)
    } else {
        pair_blocks_with_leaves(
            &mut pairs,
            deleted,
            inserted,
            policy,
            &mut notes.guessed_pairs,
        )
    };
    for (left, right) in &pairs {
        diff_matched_segment(left, right, options, edits, notes)?;
    }

    let (deleted_blocks, deleted): (Vec<_>, Vec<_>) = deleted
        .into_iter()
        .partition(|segment| unordered && segment.is_block);
    let (inserted_blocks, inserted): (Vec<_>, Vec<_>) = inserted
        .into_iter()
        .partition(|segment| unordered && segment.is_block);

    let deleted_lines = deleted
        .into_iter()
        .flat_map(|segment| segment.lines)
        .collect::<Vec<_>>();
    let inserted_lines = inserted
        .into_iter()
        .flat_map(|segment| segment.lines)
        .collect::<Vec<_>>();
    let mut chunked = line_diff(&deleted_lines, &inserted_lines, policy, level)?;
    for block in &deleted_blocks {
        let lines = block.lines.iter().map(to_diff_line).collect();
        chunked.extend(finalize_edit(lines, Vec::new(), level));
    }
    for block in &inserted_blocks {
        let lines = block.lines.iter().map(to_diff_line).collect();
        chunked.extend(finalize_edit(Vec::new(), lines, level));
    }
    Ok(chunked)
}

/// pairs blocks with the same header identity, preferring a partner with the
/// same contents and falling back to document order.
///
/// returns the pairs in left order followed by every unpaired segment of each
/// side, leaves included, in their original order. a pair made by document order
/// adds its left block's path to `guessed` when the blocks left after the identical
/// pairs that share its header differ on either side.
fn pair_blocks(
    deleted: Vec<Segment>,
    inserted: Vec<Segment>,
    policy: OrderPolicy,
    guessed: &mut Vec<netform_ir::Path>,
) -> (Vec<(Segment, Segment)>, Vec<Segment>, Vec<Segment>) {
    let prints = |segments: &[Segment]| {
        segments
            .iter()
            .map(|segment| {
                segment.is_block.then(|| {
                    (
                        header_identity(segment, policy),
                        tree_fingerprint(&segment.lines),
                    )
                })
            })
            .collect::<Vec<_>>()
    };
    let (deleted_prints, inserted_prints) = (prints(&deleted), prints(&inserted));
    let mut by_header: HashMap<u64, VecDeque<usize>> = HashMap::new();
    let mut by_contents: HashMap<(u64, u64), VecDeque<usize>> = HashMap::new();
    for (index, print) in inserted_prints.iter().enumerate() {
        if let Some((header, contents)) = *print {
            by_header.entry(header).or_default().push_back(index);
            by_contents
                .entry((header, contents))
                .or_default()
                .push_back(index);
        }
    }

    let mut inserted = inserted.into_iter().map(Some).collect::<Vec<_>>();
    let identical = deleted_prints
        .iter()
        .map(|print| print.and_then(|key| take_first(by_contents.get_mut(&key), &mut inserted)))
        .collect::<Vec<_>>();

    // per side and header, the first remaining block's contents and whether another differs.
    let mut spread: HashMap<(bool, u64), (u64, bool)> = HashMap::new();
    let remaining = deleted_prints
        .iter()
        .zip(&identical)
        .filter(|(_, partner)| partner.is_none())
        .map(|(print, _)| (false, print))
        .chain(
            inserted_prints
                .iter()
                .zip(&inserted)
                .filter(|(_, slot)| slot.is_some())
                .map(|(print, _)| (true, print)),
        );
    for (side, print) in remaining {
        if let Some((header, contents)) = *print {
            spread
                .entry((side, header))
                .and_modify(|(first, differs)| *differs |= *first != contents)
                .or_insert((contents, false));
        }
    }
    let differs = |header: u64| {
        [false, true].iter().any(|&side| {
            spread
                .get(&(side, header))
                .is_some_and(|&(_, differs)| differs)
        })
    };

    let mut pairs = Vec::new();
    let mut unpaired_deleted = Vec::new();
    for ((segment, identical), print) in deleted.into_iter().zip(identical).zip(deleted_prints) {
        let partner = identical.or_else(|| {
            let (header, _) = print?;
            let partner = take_first(by_header.get_mut(&header), &mut inserted)?;
            if differs(header) {
                guessed.push(segment.lines[0].path.clone());
            }
            Some(partner)
        });
        match partner {
            Some(right) => pairs.push((segment, right)),
            None => unpaired_deleted.push(segment),
        }
    }

    let unpaired_inserted = inserted.into_iter().flatten().collect();
    (pairs, unpaired_deleted, unpaired_inserted)
}

/// pairs each unpaired block with the first unpaired leaf of its header identity on the
/// other side, adding the left one's path to `guessed` when that side's leaves of the
/// identity differ, or the block's own side holds unpaired blocks of it that differ.
fn pair_blocks_with_leaves(
    pairs: &mut Vec<(Segment, Segment)>,
    deleted: Vec<Segment>,
    inserted: Vec<Segment>,
    policy: OrderPolicy,
    guessed: &mut Vec<netform_ir::Path>,
) -> (Vec<Segment>, Vec<Segment>) {
    let mut deleted = deleted.into_iter().map(Some).collect::<Vec<_>>();
    let mut inserted = inserted.into_iter().map(Some).collect::<Vec<_>>();
    let mut deleted_leaves = leaves_by_identity(&deleted, policy);
    let mut inserted_leaves = leaves_by_identity(&inserted, policy);
    let differing = |segments: &[Option<Segment>], leaves: &HashMap<u64, VecDeque<usize>>| {
        leaves
            .iter()
            .filter(|(_, queue)| {
                let mut prints = queue
                    .iter()
                    .filter_map(|&index| segments[index].as_ref().map(segment_fingerprint));
                let first = prints.next();
                prints.any(|print| Some(print) != first)
            })
            .map(|(&key, _)| key)
            .collect::<std::collections::HashSet<_>>()
    };
    let (deleted_differ, inserted_differ) = (
        differing(&deleted, &deleted_leaves),
        differing(&inserted, &inserted_leaves),
    );
    let blocks_differing = |segments: &[Option<Segment>]| {
        let mut first: HashMap<u64, u64> = HashMap::new();
        let mut differ = std::collections::HashSet::new();
        for block in segments.iter().flatten().filter(|segment| segment.is_block) {
            let key = header_identity(block, policy);
            let print = tree_fingerprint(&block.lines);
            if *first.entry(key).or_insert(print) != print {
                differ.insert(key);
            }
        }
        differ
    };
    let (deleted_blocks_differ, inserted_blocks_differ) =
        (blocks_differing(&deleted), blocks_differing(&inserted));

    for slot in &mut deleted {
        if let Some(block) = slot.take_if(|segment| segment.is_block) {
            let key = header_identity(&block, policy);
            match take_first(inserted_leaves.get_mut(&key), &mut inserted) {
                Some(leaf) => {
                    if inserted_differ.contains(&key) || deleted_blocks_differ.contains(&key) {
                        guessed.push(block.lines[0].path.clone());
                    }
                    pairs.push((block, leaf))
                }
                None => *slot = Some(block),
            }
        }
    }
    for slot in &mut inserted {
        if let Some(block) = slot.take_if(|segment| segment.is_block) {
            let key = header_identity(&block, policy);
            match take_first(deleted_leaves.get_mut(&key), &mut deleted) {
                Some(leaf) => {
                    if deleted_differ.contains(&key) || inserted_blocks_differ.contains(&key) {
                        guessed.push(leaf.lines[0].path.clone());
                    }
                    pairs.push((leaf, block))
                }
                None => *slot = Some(block),
            }
        }
    }

    (
        deleted.into_iter().flatten().collect(),
        inserted.into_iter().flatten().collect(),
    )
}

fn leaves_by_identity(
    segments: &[Option<Segment>],
    policy: OrderPolicy,
) -> HashMap<u64, VecDeque<usize>> {
    let mut by_identity: HashMap<u64, VecDeque<usize>> = HashMap::new();
    for (index, segment) in segments.iter().enumerate() {
        if let Some(leaf) = segment.as_ref().filter(|segment| !segment.is_block) {
            by_identity
                .entry(header_identity(leaf, policy))
                .or_default()
                .push_back(index);
        }
    }
    by_identity
}

/// takes the first segment in `queue` that is still unpaired.
fn take_first(
    queue: Option<&mut VecDeque<usize>>,
    segments: &mut [Option<Segment>],
) -> Option<Segment> {
    let queue = queue?;
    while let Some(index) = queue.pop_front() {
        if let Some(segment) = segments[index].take() {
            return Some(segment);
        }
    }
    None
}

/// hashes a block as an unordered tree: its header text plus its children's sorted fingerprints.
fn tree_fingerprint(lines: &[ComparisonLine]) -> u64 {
    let depth = lines[0].path.0.len();
    let mut children = Vec::new();
    let mut start = 1;
    while start < lines.len() {
        let child = lines[start].path.0.get(depth);
        let end = lines[start..]
            .iter()
            .position(|line| line.path.0.get(depth) != child)
            .map_or(lines.len(), |offset| start + offset);
        children.push(tree_fingerprint(&lines[start..end]));
        start = end;
    }
    children.sort_unstable();

    let mut hasher = xxhash_rust::xxh3::Xxh3Default::new();
    hasher.update(lines[0].normalized.as_bytes());
    for child in children {
        hasher.update(&child.to_le_bytes());
    }
    hasher.digest()
}

/// the key siblings are paired on, matching how `policy` buckets lines.
fn header_identity(segment: &Segment, policy: OrderPolicy) -> u64 {
    match policy {
        OrderPolicy::Unordered => unordered_key(&segment.lines[0]),
        OrderPolicy::Ordered | OrderPolicy::KeyedStable => segment.segment_key,
    }
}

/// reports text differences between the lines of two segments matched as equal.
///
/// their content keys are equal by construction, so `normalized` text is the
/// only thing that can still separate them.
fn diff_matched_lines(
    left: &[ComparisonLine],
    right: &[ComparisonLine],
    level: Level<'_>,
) -> Option<Edit> {
    let common = left.len().min(right.len());
    let mut deletes = Vec::new();
    let mut inserts = Vec::new();

    for idx in 0..common {
        if left[idx].normalized != right[idx].normalized {
            deletes.push(to_diff_line(&left[idx]));
            inserts.push(to_diff_line(&right[idx]));
        }
    }

    // a tail needs directly-constructed IR; the parser gives every block a child.
    for line in &left[common..] {
        deletes.push(to_diff_line(line));
    }
    for line in &right[common..] {
        inserts.push(to_diff_line(line));
    }

    finalize_edit(deletes, inserts, level)
}

/// the policy governing one flush.
///
/// only the per-run flush an `Ordered` level performs keys on a sibling's own
/// path; a merged flush spans siblings and takes the level policy.
fn flush_policy(
    level_policy: OrderPolicy,
    deleted: &[Segment],
    inserted: &[Segment],
    options: &DiffOptions,
) -> OrderPolicy {
    if level_policy != OrderPolicy::Ordered {
        return level_policy;
    }
    deleted
        .first()
        .or(inserted.first())
        .and_then(|segment| segment.lines.first())
        .map_or(level_policy, |line| options.policy_for_path(&line.path))
}

/// how one flush of unpaired siblings runs.
#[derive(Debug, Clone, Copy)]
struct Flush {
    /// the policy the fallback pairs them under.
    policy: OrderPolicy,
    /// whether they are left over from the in-order rule of an `ordered` level, so that any
    /// pairing among them is the fallback's.
    ordered: bool,
}

/// diffs accumulated non-matching segments: blocks sharing a header identity
/// are paired, and the rest go to a coarse line-level fallback.
///
/// after an `ordered` level's in-order rule, records each deleted sibling the fallback
/// paired with an inserted one, as a block or by a line of it: a sibling none of whose
/// lines is left out of the edits was paired with nothing.
fn flush_replaced_segments(
    deleted: &mut Vec<Segment>,
    inserted: &mut Vec<Segment>,
    flush: Flush,
    level: Level<'_>,
    options: &DiffOptions,
    edits: &mut Vec<Edit>,
    notes: &mut Notes,
) -> Result<(), DiffError> {
    if deleted.is_empty() && inserted.is_empty() {
        return Ok(());
    }

    let heads = match flush.ordered && !inserted.is_empty() {
        true => deleted
            .iter()
            .map(|segment| (segment.lines[0].path.clone(), segment.lines.len()))
            .collect(),
        false => Vec::new(),
    };
    let first_edit = edits.len();
    let mut fallback = diff_sibling_multiset(
        std::mem::take(deleted),
        std::mem::take(inserted),
        flush.policy,
        level,
        options,
        edits,
        notes,
    )?;
    edits.append(&mut fallback);
    notes
        .fallback_contexts
        .extend(paired_siblings(heads, &edits[first_edit..]));
    Ok(())
}

/// the paths in `heads`, each a sibling's path and its number of lines, of the siblings
/// some of whose lines no edit in `edits` deletes or replaces.
fn paired_siblings(heads: Vec<(netform_ir::Path, usize)>, edits: &[Edit]) -> Vec<netform_ir::Path> {
    let Some(depth) = heads.first().map(|(path, _)| path.0.len()) else {
        return Vec::new();
    };
    let mut reported: HashMap<&[usize], usize> = HashMap::new();
    for edit in edits {
        let old_lines: &[DiffLine] = match edit {
            Edit::Delete { lines, .. } => lines,
            Edit::Replace { old_lines, .. } => old_lines,
            Edit::Insert { .. } => &[],
        };
        for line in old_lines {
            if let Some(sibling) = line.path.0.get(..depth) {
                *reported.entry(sibling).or_default() += 1;
            }
        }
    }
    heads
        .into_iter()
        .filter(|(path, len)| reported.get(path.0.as_slice()).copied().unwrap_or(0) < *len)
        .map(|(path, _)| path)
        .collect()
}

pub(crate) fn build_stats(edits: &[Edit]) -> DiffStats {
    let mut stats = DiffStats::default();

    for edit in edits {
        match edit {
            Edit::Insert { lines, .. } => {
                stats.inserts += 1;
                stats.inserted_lines += lines.len();
            }
            Edit::Delete { lines, .. } => {
                stats.deletes += 1;
                stats.deleted_lines += lines.len();
            }
            Edit::Replace {
                old_lines,
                new_lines,
                ..
            } => {
                stats.replaces += 1;
                stats.replaced_old_lines += old_lines.len();
                stats.replaced_new_lines += new_lines.len();
            }
        }
    }

    stats
}

/// groups consecutive lines into segments by their path component at `depth`.
///
/// callers pass lines sharing the first `depth` components, so the component at
/// `depth` identifies each sibling: its header is at path length `depth + 1`.
fn segment_at(lines: &[ComparisonLine], depth: usize) -> Vec<Segment> {
    let mut segments = Vec::new();
    let mut current_component: Option<usize> = None;
    let mut current = Vec::new();

    for line in lines {
        let component = line.path.0.get(depth).copied().unwrap_or(usize::MAX);
        if current_component != Some(component) {
            if !current.is_empty() {
                segments.push(lines_to_segment(std::mem::take(&mut current), depth));
            }
            current_component = Some(component);
        }

        current.push(line.clone());
    }

    if !current.is_empty() {
        segments.push(lines_to_segment(current, depth));
    }

    segments
}

fn lines_to_segment(lines: Vec<ComparisonLine>, depth: usize) -> Segment {
    let is_block = lines.iter().any(|line| line.path.0.len() > depth + 1);
    let segment_key = lines.first().map(|line| line.content_key).unwrap_or(0);
    Segment {
        lines,
        segment_key,
        is_block,
    }
}

fn line_diff(
    a: &[ComparisonLine],
    b: &[ComparisonLine],
    policy: OrderPolicy,
    level: Level<'_>,
) -> Result<Vec<Edit>, DiffError> {
    match policy {
        OrderPolicy::Ordered => line_diff_ordered(a, b, level),
        OrderPolicy::Unordered => Ok(line_diff_unordered(a, b, level)),
        OrderPolicy::KeyedStable => Ok(line_diff_keyed_stable(a, b, level)),
    }
}

fn line_diff_ordered(
    a: &[ComparisonLine],
    b: &[ComparisonLine],
    level: Level<'_>,
) -> Result<Vec<Edit>, DiffError> {
    let a_tokens = a.iter().map(|line| line.content_key).collect::<Vec<_>>();
    let b_tokens = b.iter().map(|line| line.content_key).collect::<Vec<_>>();
    let ops = compute_ops(&a_tokens, &b_tokens)?;

    let mut edits = Vec::new();
    let mut i = 0usize;
    let mut j = 0usize;
    let mut pending_deletes: Vec<DiffLine> = Vec::new();
    let mut pending_inserts: Vec<DiffLine> = Vec::new();

    // pending lines arrive in diff order and must stay that way, so this path
    // hands them to finalize_edit unsorted.
    let flush = |edits: &mut Vec<Edit>,
                 deletes: &mut Vec<DiffLine>,
                 inserts: &mut Vec<DiffLine>| {
        if let Some(edit) = finalize_edit(std::mem::take(deletes), std::mem::take(inserts), level) {
            edits.push(edit);
        }
    };

    for op in ops {
        match op {
            Op::Equal => {
                flush(&mut edits, &mut pending_deletes, &mut pending_inserts);
                edits.extend(diff_matched_lines(
                    std::slice::from_ref(&a[i]),
                    std::slice::from_ref(&b[j]),
                    level,
                ));
                i += 1;
                j += 1;
            }
            Op::Delete => {
                pending_deletes.push(to_diff_line(&a[i]));
                i += 1;
            }
            Op::Insert => {
                pending_inserts.push(to_diff_line(&b[j]));
                j += 1;
            }
        }
    }

    flush(&mut edits, &mut pending_deletes, &mut pending_inserts);
    Ok(edits)
}

fn line_diff_unordered(a: &[ComparisonLine], b: &[ComparisonLine], level: Level<'_>) -> Vec<Edit> {
    line_diff_multiset(a, b, unordered_key, level)
}

fn unordered_key(line: &ComparisonLine) -> u64 {
    xxhash_rust::xxh3::xxh3_64(line.normalized.as_bytes())
}

fn line_diff_keyed_stable(
    a: &[ComparisonLine],
    b: &[ComparisonLine],
    level: Level<'_>,
) -> Vec<Edit> {
    line_diff_multiset(a, b, |line| line.content_key, level)
}

fn line_diff_multiset<F>(
    a: &[ComparisonLine],
    b: &[ComparisonLine],
    key_fn: F,
    level: Level<'_>,
) -> Vec<Edit>
where
    F: Fn(&ComparisonLine) -> u64,
{
    let mut a_buckets: HashMap<u64, Vec<&ComparisonLine>> = HashMap::new();
    let mut b_buckets: HashMap<u64, Vec<&ComparisonLine>> = HashMap::new();

    for line in a {
        a_buckets.entry(key_fn(line)).or_default().push(line);
    }
    for line in b {
        b_buckets.entry(key_fn(line)).or_default().push(line);
    }

    let mut all_keys: Vec<_> = a_buckets
        .keys()
        .copied()
        .chain(b_buckets.keys().copied())
        .collect();
    all_keys.sort_unstable();
    all_keys.dedup();

    let mut edits = Vec::new();
    for key in all_keys {
        // a key's lines can differ in text (FortiOS `set` fields), so only equal text cancels.
        let mut unmatched: HashMap<&str, VecDeque<&ComparisonLine>> = HashMap::new();
        for line in b_buckets.remove(&key).unwrap_or_default() {
            unmatched
                .entry(&line.normalized)
                .or_default()
                .push_back(line);
        }
        let mut bucket_deletes = Vec::new();
        for line in a_buckets.remove(&key).unwrap_or_default() {
            let cancelled = unmatched
                .get_mut(line.normalized.as_str())
                .and_then(VecDeque::pop_front);
            if cancelled.is_none() {
                bucket_deletes.push(to_diff_line(line));
            }
        }
        let bucket_inserts = unmatched
            .into_values()
            .flatten()
            .map(to_diff_line)
            .collect();

        edits.extend(finalize_chunked_edits(
            bucket_deletes,
            bucket_inserts,
            level,
        ));
    }

    edits
}

/// turns a chunk collected by the multiset paths into a single edit.
///
/// the multiset paths gather lines bucket by bucket, so the chunk has no
/// meaningful order until it is sorted here.
fn finalize_chunked_edits(
    mut deletes: Vec<DiffLine>,
    mut inserts: Vec<DiffLine>,
    level: Level<'_>,
) -> Vec<Edit> {
    deletes.sort_by(|a, b| {
        a.content_key
            .cmp(&b.content_key)
            .then_with(|| a.occurrence_key.cmp(&b.occurrence_key))
            .then_with(|| a.path.0.cmp(&b.path.0))
    });
    inserts.sort_by(|a, b| {
        a.content_key
            .cmp(&b.content_key)
            .then_with(|| a.occurrence_key.cmp(&b.occurrence_key))
            .then_with(|| a.path.0.cmp(&b.path.0))
    });

    finalize_edit(deletes, inserts, level).into_iter().collect()
}

/// builds the edit describing a chunk of deleted and inserted lines among the children
/// of `level`, or `None` when both sides are empty.
///
/// anchors and keys are taken from the first line of each side, so callers must
/// pass the lines in the order the edit should report them.
fn finalize_edit(deletes: Vec<DiffLine>, inserts: Vec<DiffLine>, level: Level<'_>) -> Option<Edit> {
    if !deletes.is_empty() && !inserts.is_empty() {
        return Some(Edit::Replace {
            old_at_key: deletes.first().map(|line| line.occurrence_key),
            new_at_key: inserts.first().map(|line| line.occurrence_key),
            left_anchor: deletes.first().map(to_anchor),
            right_anchor: inserts.first().map(to_anchor),
            old_lines: deletes,
            new_lines: inserts,
        });
    }

    if !deletes.is_empty() {
        return Some(Edit::Delete {
            at_key: deletes.first().map(|line| line.occurrence_key),
            left_anchor: deletes.first().map(to_anchor),
            right_anchor: None,
            lines: deletes,
        });
    }

    if !inserts.is_empty() {
        return Some(Edit::Insert {
            at_key: inserts.first().map(|line| line.occurrence_key),
            left_anchor: None,
            right_anchor: inserts.first().map(to_anchor),
            context_path: inserts.first().and_then(|line| level.context(line)),
            lines: inserts,
        });
    }

    None
}

fn to_diff_line(line: &ComparisonLine) -> DiffLine {
    DiffLine {
        content_key: line.content_key,
        occurrence_key: line.occurrence_key,
        text: line.original.clone(),
        path: line.path.clone(),
        span: line.span.clone(),
    }
}

fn to_anchor(line: &DiffLine) -> EditAnchor {
    EditAnchor {
        path: line.path.clone(),
        span: line.span.clone(),
    }
}

/// compact snapshot of the v-vector at a single Myers edit step.
///
/// at step d, only diagonals -d, -d+2, ..., d are live (d+1 values).
/// storing just those instead of cloning the full v-vector (length
/// 2*(a+b)+3) reduces trace memory from O(D*(a+b)) to O(D^2).
struct TraceSnapshot {
    d: isize,
    values: Vec<isize>,
}

impl TraceSnapshot {
    fn capture(d: isize, v: &[isize], offset: isize) -> Self {
        let count = (d + 1) as usize;
        let mut values = Vec::with_capacity(count);
        let mut k = -d;
        while k <= d {
            values.push(v[(k + offset) as usize]);
            k += 2;
        }
        TraceSnapshot { d, values }
    }

    fn get(&self, k: isize) -> isize {
        self.values[((k + self.d) / 2) as usize]
    }
}

pub(crate) fn compute_ops(a: &[u64], b: &[u64]) -> Result<Vec<Op>, DiffError> {
    if a.is_empty() {
        return Ok(vec![Op::Insert; b.len()]);
    }
    if b.is_empty() {
        return Ok(vec![Op::Delete; a.len()]);
    }

    let n = a.len() as isize;
    let m = b.len() as isize;
    let max = (a.len() + b.len()) as isize;
    let offset = max + 1;
    let v_len = (2 * max + 3) as usize;

    // Myers SES trace over diagonals. this avoids the quadratic LCS matrix and
    // remains deterministic for a fixed input/order.
    let mut v = vec![0isize; v_len];
    let mut trace: Vec<TraceSnapshot> = Vec::with_capacity((max + 1) as usize);

    for d in 0..=max {
        // diagonals are visited in steps of 2, so writes to v[idx] (diagonal k)
        // never collide with reads from v[idx-1] (k-1) or v[idx+1] (k+1) —
        // those diagonals have opposite parity and still hold their d-1 values.
        // this lets us mutate v in-place and snapshot the live diagonals only,
        // instead of cloning the entire v-vector into the trace.
        let mut k = -d;
        while k <= d {
            let idx = (k + offset) as usize;
            let take_down = k == -d || (k != d && v[idx - 1] < v[idx + 1]);
            let mut x = if take_down {
                v[idx + 1]
            } else {
                v[idx - 1] + 1
            };
            let mut y = x - k;

            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            v[idx] = x;

            if x >= n && y >= m {
                trace.push(TraceSnapshot::capture(d, &v, offset));
                return Ok(backtrack_ops(a, b, &trace));
            }
            k += 2;
        }
        trace.push(TraceSnapshot::capture(d, &v, offset));
    }

    Err(DiffError::SesNotConverged {
        a_len: a.len(),
        b_len: b.len(),
    })
}

fn backtrack_ops(a: &[u64], b: &[u64], trace: &[TraceSnapshot]) -> Vec<Op> {
    let mut x = a.len() as isize;
    let mut y = b.len() as isize;
    let mut rev_ops = Vec::new();

    for d in (1..trace.len()).rev() {
        let d = d as isize;
        let k = x - y;
        let prev = &trace[(d - 1) as usize];
        let go_down = k == -d || (k != d && prev.get(k - 1) < prev.get(k + 1));
        let prev_k = if go_down { k + 1 } else { k - 1 };
        let prev_x = prev.get(prev_k);
        let prev_y = prev_x - prev_k;

        while x > prev_x && y > prev_y {
            rev_ops.push(Op::Equal);
            x -= 1;
            y -= 1;
        }

        if x == prev_x {
            rev_ops.push(Op::Insert);
            y -= 1;
        } else {
            rev_ops.push(Op::Delete);
            x -= 1;
        }
    }

    while x > 0 && y > 0 && a[(x - 1) as usize] == b[(y - 1) as usize] {
        rev_ops.push(Op::Equal);
        x -= 1;
        y -= 1;
    }
    while x > 0 {
        rev_ops.push(Op::Delete);
        x -= 1;
    }
    while y > 0 {
        rev_ops.push(Op::Insert);
        y -= 1;
    }

    rev_ops.reverse();
    rev_ops
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{OrderPolicyConfig, OrderPolicyOverride};
    use netform_ir::{Path, Span, TriviaKind};

    fn span(line: usize) -> Span {
        Span {
            line,
            start_byte: 0,
            end_byte: 10,
        }
    }

    fn cline(text: &str, content_key: u64, path: Vec<usize>) -> ComparisonLine {
        let occurrence_key = crate::model::derive_occurrence_key(content_key, 1);
        ComparisonLine {
            content_key,
            occurrence_key,
            key_hint: None,
            normalized: text.to_string(),
            original: text.to_string(),
            path: Path(path.clone()),
            span: span(path.last().copied().unwrap_or(0)),
            trivia: TriviaKind::Content,
        }
    }

    fn dline(text: &str, content_key: u64, line: usize) -> DiffLine {
        DiffLine {
            content_key,
            occurrence_key: crate::model::derive_occurrence_key(content_key, 1),
            text: text.to_string(),
            path: Path(vec![line]),
            span: span(line),
        }
    }

    fn view(lines: Vec<ComparisonLine>) -> ComparisonView {
        ComparisonView { lines }
    }

    fn default_options() -> DiffOptions {
        DiffOptions::default()
    }

    fn assert_only_class_map_header_replace(edits: &[Edit]) {
        assert_eq!(
            edits.len(),
            1,
            "only the header change should surface: {edits:?}"
        );
        match &edits[0] {
            Edit::Replace {
                old_lines,
                new_lines,
                ..
            } => {
                assert_eq!(old_lines.len(), 1);
                assert_eq!(new_lines.len(), 1);
                assert_eq!(old_lines[0].text, "class-map match-any VOICE");
                assert_eq!(new_lines[0].text, "class-map match-all VOICE");
            }
            other => panic!("expected a header Replace, got {other:?}"),
        }
    }

    #[test]
    fn compute_ops_cases() {
        use Op::{Delete, Equal, Insert};
        let cases: &[(&[u64], &[u64], &[Op])] = &[
            (&[1, 2, 3], &[1, 2, 3], &[Equal, Equal, Equal]),
            (&[], &[1, 2], &[Insert, Insert]),
            (&[1, 2], &[], &[Delete, Delete]),
            (&[], &[], &[]),
            (&[1, 3], &[1, 2, 3], &[Equal, Insert, Equal]),
            (&[1, 2, 3], &[1, 3], &[Equal, Delete, Equal]),
            (&[1, 2], &[3, 4], &[Delete, Delete, Insert, Insert]),
        ];
        for &(a, b, expected) in cases {
            assert_eq!(compute_ops(a, b).unwrap(), expected, "{a:?} -> {b:?}");
        }
    }

    #[test]
    fn compute_ops_preserves_length_invariant() {
        let a = [10, 20, 30, 40];
        let b = [10, 25, 30, 50];
        let ops = compute_ops(&a, &b).unwrap();
        let mut ai = 0usize;
        let mut bi = 0usize;
        for op in &ops {
            match op {
                Op::Equal => {
                    ai += 1;
                    bi += 1;
                }
                Op::Delete => ai += 1,
                Op::Insert => bi += 1,
            }
        }
        assert_eq!(ai, a.len());
        assert_eq!(bi, b.len());
    }

    #[test]
    fn build_stats_counts_inserts() {
        let edits = vec![Edit::Insert {
            at_key: Some(1),
            left_anchor: None,
            right_anchor: None,
            context_path: None,
            lines: vec![
                DiffLine {
                    content_key: 1,
                    occurrence_key: 1,
                    text: "a".into(),
                    path: Path(vec![0]),
                    span: span(0),
                },
                DiffLine {
                    content_key: 2,
                    occurrence_key: 2,
                    text: "b".into(),
                    path: Path(vec![1]),
                    span: span(1),
                },
            ],
        }];
        let stats = build_stats(&edits);
        assert_eq!(stats.inserts, 1);
        assert_eq!(stats.inserted_lines, 2);
        assert_eq!(stats.deletes, 0);
    }

    #[test]
    fn build_stats_counts_replaces() {
        let edits = vec![Edit::Replace {
            old_at_key: Some(1),
            new_at_key: Some(2),
            left_anchor: None,
            right_anchor: None,
            old_lines: vec![DiffLine {
                content_key: 1,
                occurrence_key: 1,
                text: "old".into(),
                path: Path(vec![0]),
                span: span(0),
            }],
            new_lines: vec![
                DiffLine {
                    content_key: 2,
                    occurrence_key: 2,
                    text: "new1".into(),
                    path: Path(vec![0]),
                    span: span(0),
                },
                DiffLine {
                    content_key: 3,
                    occurrence_key: 3,
                    text: "new2".into(),
                    path: Path(vec![1]),
                    span: span(1),
                },
            ],
        }];
        let stats = build_stats(&edits);
        assert_eq!(stats.replaces, 1);
        assert_eq!(stats.replaced_old_lines, 1);
        assert_eq!(stats.replaced_new_lines, 2);
    }

    #[test]
    fn build_stats_accumulates_mixed_edits() {
        let edits = vec![
            Edit::Insert {
                at_key: Some(1),
                left_anchor: None,
                right_anchor: None,
                context_path: None,
                lines: vec![DiffLine {
                    content_key: 1,
                    occurrence_key: 1,
                    text: "i".into(),
                    path: Path(vec![0]),
                    span: span(0),
                }],
            },
            Edit::Delete {
                at_key: Some(2),
                left_anchor: None,
                right_anchor: None,
                lines: vec![DiffLine {
                    content_key: 2,
                    occurrence_key: 2,
                    text: "d".into(),
                    path: Path(vec![1]),
                    span: span(1),
                }],
            },
            Edit::Insert {
                at_key: Some(3),
                left_anchor: None,
                right_anchor: None,
                context_path: None,
                lines: vec![DiffLine {
                    content_key: 3,
                    occurrence_key: 3,
                    text: "i2".into(),
                    path: Path(vec![2]),
                    span: span(2),
                }],
            },
        ];
        let stats = build_stats(&edits);
        assert_eq!(stats.inserts, 2);
        assert_eq!(stats.deletes, 1);
        assert_eq!(stats.inserted_lines, 2);
        assert_eq!(stats.deleted_lines, 1);
    }

    #[test]
    fn build_segments_groups_same_root() {
        let v = view(vec![
            cline("interface Eth1", 100, vec![0]),
            cline("  description foo", 101, vec![0, 0]),
            cline("  mtu 9000", 102, vec![0, 1]),
        ]);
        let segs = segment_at(&v.lines, 0);
        assert_eq!(segs.len(), 1);
        assert_eq!(segs[0].lines.len(), 3);
        assert!(segs[0].is_block);
    }

    #[test]
    fn build_segments_splits_different_roots() {
        let v = view(vec![
            cline("interface Eth1", 100, vec![0]),
            cline("  description foo", 101, vec![0, 0]),
            cline("interface Eth2", 200, vec![1]),
            cline("  description bar", 201, vec![1, 0]),
        ]);
        let segs = segment_at(&v.lines, 0);
        assert_eq!(segs.len(), 2);
        assert_eq!(segs[0].segment_key, 100);
        assert_eq!(segs[1].segment_key, 200);
    }

    #[test]
    fn build_segments_flat_lines_are_not_blocks() {
        let v = view(vec![
            cline("hostname a", 100, vec![0]),
            cline("hostname b", 200, vec![1]),
        ]);
        let segs = segment_at(&v.lines, 0);
        assert_eq!(segs.len(), 2);
        assert!(!segs[0].is_block);
        assert!(!segs[1].is_block);
    }

    #[test]
    fn diff_views_identical_inputs_emit_no_edits() {
        for a in [
            view(vec![]),
            view(vec![
                cline("hostname router1", 100, vec![0]),
                cline("ip route 0.0.0.0/0 10.0.0.1", 200, vec![1]),
            ]),
        ] {
            let result = diff_views(&a, &a.clone(), &default_options()).unwrap();
            assert!(result.edits.is_empty(), "{:?}", a.lines);
        }
    }

    #[test]
    fn diff_views_detects_flat_insertion() {
        let a = view(vec![cline("hostname router1", 100, vec![0])]);
        let b = view(vec![
            cline("hostname router1", 100, vec![0]),
            cline("ip route default", 200, vec![1]),
        ]);
        let result = diff_views(&a, &b, &default_options()).unwrap();
        assert!(
            matches!(&result.edits[..], [Edit::Insert { lines, .. }] if lines.len() == 1 && lines[0].text == "ip route default"),
            "{:?}",
            result.edits
        );
    }

    #[test]
    fn diff_views_detects_flat_deletion() {
        let a = view(vec![
            cline("hostname router1", 100, vec![0]),
            cline("ip route default", 200, vec![1]),
        ]);
        let b = view(vec![cline("hostname router1", 100, vec![0])]);
        let result = diff_views(&a, &b, &default_options()).unwrap();
        assert!(
            matches!(&result.edits[..], [Edit::Delete { lines, .. }] if lines.len() == 1 && lines[0].text == "ip route default"),
            "{:?}",
            result.edits
        );
    }

    #[test]
    fn diff_views_block_children_diffed_when_headers_match() {
        let a = view(vec![
            cline("interface Eth1", 100, vec![0]),
            cline("  description old", 101, vec![0, 0]),
            cline("  mtu 9000", 102, vec![0, 1]),
        ]);
        let b = view(vec![
            cline("interface Eth1", 100, vec![0]),
            cline("  description new", 201, vec![0, 0]),
            cline("  mtu 9000", 102, vec![0, 1]),
        ]);
        let result = diff_views(&a, &b, &default_options()).unwrap();
        assert_eq!(result.edits.len(), 1, "{:?}", result.edits);
        match &result.edits[0] {
            Edit::Replace {
                old_lines,
                new_lines,
                ..
            } => {
                assert_eq!(old_lines.len(), 1);
                assert_eq!(new_lines.len(), 1);
                assert_eq!(old_lines[0].text, "  description old");
                assert_eq!(new_lines[0].text, "  description new");
            }
            _ => panic!("expected Replace"),
        }
    }

    #[test]
    fn matched_leaf_value_change_is_reported() {
        // a stabilising key hint gives both lines the same content key.
        let a = view(vec![cline("set hostname edge-1", 100, vec![0])]);
        let b = view(vec![cline("set hostname edge-2", 100, vec![0])]);

        let result = diff_views(&a, &b, &default_options()).unwrap();
        let [
            Edit::Replace {
                old_lines,
                new_lines,
                ..
            },
        ] = &result.edits[..]
        else {
            panic!("expected a single Replace, got {:?}", result.edits);
        };
        assert_eq!(old_lines[0].text, "set hostname edge-1");
        assert_eq!(new_lines[0].text, "set hostname edge-2");
        assert!(result.fallback_contexts.is_empty());
    }

    #[test]
    fn matched_leaf_child_value_change_is_reported() {
        let a = view(vec![
            cline("config system global", 100, vec![0]),
            cline("    set hostname edge-1", 200, vec![0, 0]),
            cline("end", 300, vec![0, 1]),
        ]);
        let b = view(vec![
            cline("config system global", 100, vec![0]),
            cline("    set hostname edge-2", 200, vec![0, 0]),
            cline("end", 300, vec![0, 1]),
        ]);

        let result = diff_views(&a, &b, &default_options()).unwrap();
        let [
            Edit::Replace {
                old_lines,
                new_lines,
                ..
            },
        ] = &result.edits[..]
        else {
            panic!("expected a single Replace, got {:?}", result.edits);
        };
        assert_eq!(old_lines[0].text, "    set hostname edge-1");
        assert_eq!(new_lines[0].text, "    set hostname edge-2");
    }

    #[test]
    fn matched_segment_with_children_on_one_side_only_reports_them() {
        // same segment key, but only the left side kept any children.
        let with_children = view(vec![
            cline("interface Eth1", 100, vec![0]),
            cline("  mtu 9000", 200, vec![0, 0]),
        ]);
        let header_only = view(vec![cline("interface Eth1", 100, vec![0])]);

        let dropped = diff_views(&with_children, &header_only, &default_options()).unwrap();
        let [Edit::Delete { lines, .. }] = &dropped.edits[..] else {
            panic!("expected a single Delete, got {:?}", dropped.edits);
        };
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "  mtu 9000");

        let added = diff_views(&header_only, &with_children, &default_options()).unwrap();
        let [Edit::Insert { lines, .. }] = &added.edits[..] else {
            panic!("expected a single Insert, got {:?}", added.edits);
        };
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].text, "  mtu 9000");
    }

    #[test]
    fn diff_views_block_header_change_emitted_when_keys_collide() {
        // colliding headers (same key, different text): the change surfaces as
        // a Replace before the child edits.
        let a = view(vec![
            cline("class-map match-any VOICE", 100, vec![0]),
            cline("  match dscp ef", 101, vec![0, 0]),
        ]);
        let b = view(vec![
            cline("class-map match-all VOICE", 100, vec![0]),
            cline("  match dscp af31", 201, vec![0, 0]),
        ]);
        let result = diff_views(&a, &b, &default_options()).unwrap();
        assert!(result.edits.len() >= 2, "expected header + child edits");

        match &result.edits[0] {
            Edit::Replace {
                old_lines,
                new_lines,
                ..
            } => {
                assert_eq!(old_lines.len(), 1);
                assert_eq!(new_lines.len(), 1);
                assert_eq!(old_lines[0].text, "class-map match-any VOICE");
                assert_eq!(new_lines[0].text, "class-map match-all VOICE");
            }
            other => panic!("expected header Replace first, got {other:?}"),
        }

        // the child change follows the header edit.
        let child_texts: Vec<&str> = result.edits[1..]
            .iter()
            .flat_map(|e| match e {
                Edit::Replace {
                    old_lines,
                    new_lines,
                    ..
                } => old_lines
                    .iter()
                    .chain(new_lines.iter())
                    .map(|l| l.text.as_str())
                    .collect::<Vec<_>>(),
                Edit::Insert { lines, .. } | Edit::Delete { lines, .. } => {
                    lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>()
                }
            })
            .collect();
        assert!(child_texts.contains(&"  match dscp ef"));
        assert!(child_texts.contains(&"  match dscp af31"));
    }

    #[test]
    fn diff_views_block_header_unchanged_emits_no_header_replace() {
        // identical headers with a changed child: only the child edit, no
        // spurious header Replace.
        let a = view(vec![
            cline("class-map match-any VOICE", 100, vec![0]),
            cline("  match dscp ef", 101, vec![0, 0]),
        ]);
        let b = view(vec![
            cline("class-map match-any VOICE", 100, vec![0]),
            cline("  match dscp af31", 201, vec![0, 0]),
        ]);
        let result = diff_views(&a, &b, &default_options()).unwrap();
        let header_edits = result
            .edits
            .iter()
            .filter(|e| match e {
                Edit::Replace {
                    old_lines,
                    new_lines,
                    ..
                } => old_lines
                    .iter()
                    .chain(new_lines.iter())
                    .any(|l| l.text == "class-map match-any VOICE"),
                Edit::Insert { lines, .. } | Edit::Delete { lines, .. } => {
                    lines.iter().any(|l| l.text == "class-map match-any VOICE")
                }
            })
            .count();
        assert_eq!(header_edits, 0, "unchanged header must not be reported");
    }

    #[test]
    fn colliding_block_header_change_surfaces_whether_top_level_or_nested() {
        // the top-level case:
        let a_top = view(vec![
            cline("class-map match-any VOICE", 200, vec![0]),
            cline("  match dscp ef", 300, vec![0, 0]),
        ]);
        let b_top = view(vec![
            cline("class-map match-all VOICE", 200, vec![0]),
            cline("  match dscp ef", 300, vec![0, 0]),
        ]);
        let top = diff_views(&a_top, &b_top, &default_options()).unwrap();
        assert_only_class_map_header_replace(&top.edits);

        // the same collision nested inside a matched block.
        let a_nested = view(vec![
            cline("policy-map PM", 100, vec![0]),
            cline("class-map match-any VOICE", 200, vec![0, 0]),
            cline("  match dscp ef", 300, vec![0, 0, 0]),
        ]);
        let b_nested = view(vec![
            cline("policy-map PM", 100, vec![0]),
            cline("class-map match-all VOICE", 200, vec![0, 0]),
            cline("  match dscp ef", 300, vec![0, 0, 0]),
        ]);
        let nested = diff_views(&a_nested, &b_nested, &default_options()).unwrap();
        assert_only_class_map_header_replace(&nested.edits);
    }

    #[test]
    fn order_policy_override_suppresses_the_reorder_whether_shallow_or_deep() {
        // a pure reorder of two children of the block at [0].
        let shallow_a = view(vec![
            cline("block A", 100, vec![0]),
            cline("  child one", 301, vec![0, 0]),
            cline("  child two", 302, vec![0, 1]),
        ]);
        let shallow_b = view(vec![
            cline("block A", 100, vec![0]),
            cline("  child two", 302, vec![0, 0]),
            cline("  child one", 301, vec![0, 1]),
        ]);

        // the same reorder, one level deeper — under the nested block at [0, 0].
        let deep_a = view(vec![
            cline("block A", 100, vec![0]),
            cline("  block B", 200, vec![0, 0]),
            cline("    child one", 301, vec![0, 0, 0]),
            cline("    child two", 302, vec![0, 0, 1]),
        ]);
        let deep_b = view(vec![
            cline("block A", 100, vec![0]),
            cline("  block B", 200, vec![0, 0]),
            cline("    child two", 302, vec![0, 0, 0]),
            cline("    child one", 301, vec![0, 0, 1]),
        ]);

        let unordered_at = |prefix: Vec<usize>| {
            DiffOptions::default().with_order_policy(OrderPolicyConfig {
                default: OrderPolicy::Ordered,
                overrides: vec![OrderPolicyOverride {
                    context_prefix: prefix,
                    policy: OrderPolicy::Unordered,
                }],
            })
        };

        // both reorders are real changes under the default ordered policy.
        assert!(
            !diff_views(&shallow_a, &shallow_b, &default_options())
                .unwrap()
                .edits
                .is_empty()
        );
        assert!(
            !diff_views(&deep_a, &deep_b, &default_options())
                .unwrap()
                .edits
                .is_empty()
        );

        // a shallow [0] override suppresses the shallow reorder.
        let shallow = diff_views(&shallow_a, &shallow_b, &unordered_at(vec![0])).unwrap();
        assert!(
            shallow.edits.is_empty(),
            "shallow override should suppress the reorder: {:?}",
            shallow.edits
        );

        // a deep [0, 0] override suppresses the deep reorder.
        let deep = diff_views(&deep_a, &deep_b, &unordered_at(vec![0, 0])).unwrap();
        assert!(
            deep.edits.is_empty(),
            "deep override should suppress the reorder: {:?}",
            deep.edits
        );
    }

    fn default_policy(policy: OrderPolicy) -> DiffOptions {
        DiffOptions::default().with_order_policy(OrderPolicyConfig {
            default: policy,
            overrides: Vec::new(),
        })
    }

    fn root_reorder_pair() -> (ComparisonView, ComparisonView) {
        (
            view(vec![
                cline("set system host-name edge-1", 100, vec![0]),
                cline("set system domain-name example.com", 200, vec![1]),
            ]),
            view(vec![
                cline("set system domain-name example.com", 200, vec![0]),
                cline("set system host-name edge-1", 100, vec![1]),
            ]),
        )
    }

    fn edit_texts(edits: &[Edit]) -> Vec<&str> {
        edits
            .iter()
            .flat_map(|edit| match edit {
                Edit::Delete { lines, .. } | Edit::Insert { lines, .. } => lines
                    .iter()
                    .map(|line| line.text.as_str())
                    .collect::<Vec<_>>(),
                Edit::Replace {
                    old_lines,
                    new_lines,
                    ..
                } => old_lines
                    .iter()
                    .chain(new_lines.iter())
                    .map(|line| line.text.as_str())
                    .collect::<Vec<_>>(),
            })
            .collect()
    }

    #[test]
    fn root_level_reorder_cancels_under_unordered_and_keyed_stable() {
        let (a, b) = root_reorder_pair();
        for policy in [OrderPolicy::Unordered, OrderPolicy::KeyedStable] {
            let result = diff_views(&a, &b, &default_policy(policy)).unwrap();
            assert!(
                result.edits.is_empty(),
                "a pure root-level reorder is not drift under {policy:?}: {:?}",
                result.edits
            );
            assert!(
                result.fallback_contexts.is_empty(),
                "a diff that reports nothing must not warn about an unreliable region: {:?}",
                result.fallback_contexts
            );
        }
    }

    #[test]
    fn root_level_reorder_with_a_value_change_reports_only_the_change() {
        let a = view(vec![
            cline("set system host-name edge-1", 100, vec![0]),
            cline("set system domain-name example.com", 200, vec![1]),
        ]);
        let b = view(vec![
            cline("set system domain-name example.com", 200, vec![0]),
            cline("set system host-name edge-2", 100, vec![1]),
        ]);

        for policy in [OrderPolicy::Unordered, OrderPolicy::KeyedStable] {
            let result = diff_views(&a, &b, &default_policy(policy)).unwrap();
            let texts = edit_texts(&result.edits);
            assert!(
                texts.contains(&"set system host-name edge-1")
                    && texts.contains(&"set system host-name edge-2"),
                "{policy:?} must still report the value change: {:?}",
                result.edits
            );
            assert!(
                !texts.contains(&"set system domain-name example.com"),
                "{policy:?} must not report the reordered-but-unchanged line: {:?}",
                result.edits
            );
        }
    }

    #[test]
    fn root_level_reorder_with_an_added_line_reports_only_the_addition() {
        let a = view(vec![
            cline("set system host-name edge-1", 100, vec![0]),
            cline("set system domain-name example.com", 200, vec![1]),
        ]);
        let b = view(vec![
            cline("set system domain-name example.com", 200, vec![0]),
            cline("set system host-name edge-1", 100, vec![1]),
            cline("set system time-zone UTC", 300, vec![2]),
        ]);

        let result = diff_views(&a, &b, &default_policy(OrderPolicy::Unordered)).unwrap();
        assert_eq!(
            edit_texts(&result.edits),
            vec!["set system time-zone UTC"],
            "only the added line is drift: {:?}",
            result.edits
        );
    }

    #[test]
    fn root_level_block_reorder_cancels_under_unordered() {
        let a = view(vec![
            cline("interface Eth1", 100, vec![0]),
            cline("  description uplink", 301, vec![0, 0]),
            cline("  mtu 9000", 302, vec![0, 1]),
            cline("interface Eth2", 200, vec![1]),
            cline("  description peer", 401, vec![1, 0]),
        ]);
        let b = view(vec![
            cline("interface Eth2", 200, vec![0]),
            cline("  description peer", 401, vec![0, 0]),
            cline("interface Eth1", 100, vec![1]),
            cline("  description uplink", 301, vec![1, 0]),
            cline("  mtu 9000", 302, vec![1, 1]),
        ]);

        let result = diff_views(&a, &b, &default_policy(OrderPolicy::Unordered)).unwrap();
        assert!(
            result.edits.is_empty(),
            "swapping two whole root blocks is not drift under unordered: {:?}",
            result.edits
        );
    }

    #[test]
    fn root_level_reorder_under_ordered_reports_a_delete_and_an_insert() {
        let (a, b) = root_reorder_pair();
        let result = diff_views(&a, &b, &default_policy(OrderPolicy::Ordered)).unwrap();

        assert_eq!(result.edits.len(), 2, "{:?}", result.edits);
        assert!(
            matches!(&result.edits[0], Edit::Insert { lines, .. }
                if lines.len() == 1 && lines[0].text == "set system domain-name example.com"),
            "{:?}",
            result.edits[0]
        );
        assert!(
            matches!(&result.edits[1], Edit::Delete { lines, .. }
                if lines.len() == 1 && lines[0].text == "set system domain-name example.com"),
            "{:?}",
            result.edits[1]
        );
        assert!(
            result.fallback_contexts.is_empty(),
            "the fallback pairs neither moved line: {:?}",
            result.fallback_contexts
        );
    }

    fn renamed_block_with_reordered_children() -> (ComparisonView, ComparisonView) {
        (
            view(vec![
                cline("ip access-list extended ACL-IN", 100, vec![0]),
                cline(" permit tcp any any eq 443", 201, vec![0, 0]),
                cline(" permit tcp any any eq 80", 202, vec![0, 1]),
                cline("interface Gi0/1", 300, vec![1]),
                cline(" description uplink", 301, vec![1, 0]),
            ]),
            view(vec![
                cline("ip access-list extended ACL-OUT", 110, vec![0]),
                cline(" permit tcp any any eq 80", 202, vec![0, 0]),
                cline(" permit tcp any any eq 443", 201, vec![0, 1]),
                cline("interface Gi0/1", 300, vec![1]),
                cline(" description uplink", 301, vec![1, 0]),
            ]),
        )
    }

    #[test]
    fn root_level_segment_override_governs_the_fallback_flush() {
        let (a, b) = renamed_block_with_reordered_children();
        let options = DiffOptions::default().with_order_policy(OrderPolicyConfig {
            default: OrderPolicy::Ordered,
            overrides: vec![OrderPolicyOverride {
                context_prefix: vec![0],
                policy: OrderPolicy::Unordered,
            }],
        });

        let result = diff_views(&a, &b, &options).unwrap();
        let mut texts = edit_texts(&result.edits);
        texts.sort_unstable();
        assert_eq!(
            texts,
            vec![
                " permit tcp any any eq 443",
                " permit tcp any any eq 443",
                " permit tcp any any eq 80",
                " permit tcp any any eq 80",
                "ip access-list extended ACL-IN",
                "ip access-list extended ACL-OUT",
            ],
            "an override on this segment makes the flush report each ACL whole: {:?}",
            result.edits
        );
    }

    #[test]
    fn renamed_block_without_an_override_reports_its_reordered_children() {
        let (a, b) = renamed_block_with_reordered_children();
        let result = diff_views(&a, &b, &default_policy(OrderPolicy::Ordered)).unwrap();
        let mut texts = edit_texts(&result.edits);
        texts.sort_unstable();
        assert_eq!(
            texts,
            vec![
                " permit tcp any any eq 443",
                " permit tcp any any eq 443",
                "ip access-list extended ACL-IN",
                "ip access-list extended ACL-OUT",
            ],
            "without an override the ordered fallback reports the renamed header and the moved child: {:?}",
            result.edits
        );
    }

    #[test]
    fn fallback_runs_at_an_unordered_level_are_not_flagged() {
        let a = view(vec![
            cline("interface Eth1", 100, vec![0]),
            cline("  mtu 9000", 101, vec![0, 0]),
            cline("interface Common", 200, vec![1]),
            cline("  foo", 201, vec![1, 0]),
            cline("interface Eth3", 300, vec![2]),
            cline("  mtu 1500", 301, vec![2, 0]),
        ]);
        let b = view(vec![
            cline("interface Eth2", 110, vec![0]),
            cline("  mtu 9000", 101, vec![0, 0]),
            cline("interface Common", 200, vec![1]),
            cline("  foo", 201, vec![1, 0]),
            cline("interface Eth4", 310, vec![2]),
            cline("  mtu 1500", 301, vec![2, 0]),
        ]);

        let result = diff_views(&a, &b, &default_policy(OrderPolicy::Unordered)).unwrap();
        assert!(!result.edits.is_empty(), "both renames are drift");
        assert!(
            result.fallback_contexts.is_empty(),
            "an unordered level pairs in any order, so nothing is a fallback: {:?}",
            result.fallback_contexts
        );
    }

    fn firewall_policies(first: &str, second: &str) -> ComparisonView {
        view(vec![
            cline("config firewall policy", 100, vec![0]),
            cline("    edit 1", 200, vec![0, 0]),
            cline(first, 201, vec![0, 0, 0]),
            cline("    next", 202, vec![0, 0, 1]),
            cline("    edit 2", 300, vec![0, 1]),
            cline(second, 301, vec![0, 1, 0]),
            cline("    next", 302, vec![0, 1, 1]),
            cline("end", 101, vec![0, 2]),
        ])
    }

    #[test]
    fn values_swapped_between_nested_blocks_are_reported_under_every_policy() {
        let accept = "        set action accept";
        let deny = "        set action deny";
        let a = firewall_policies(accept, deny);
        let b = firewall_policies(deny, accept);

        for policy in [
            OrderPolicy::Ordered,
            OrderPolicy::Unordered,
            OrderPolicy::KeyedStable,
        ] {
            let result = diff_views(&a, &b, &default_policy(policy)).unwrap();
            let texts = edit_texts(&result.edits);
            assert_eq!(
                (
                    texts.iter().filter(|text| **text == accept).count(),
                    texts.iter().filter(|text| **text == deny).count(),
                ),
                (2, 2),
                "{policy:?} must report both moved values: {:?}",
                result.edits
            );
        }
    }

    #[test]
    fn nested_block_reorder_still_cancels_under_unordered_and_keyed_stable() {
        let a = firewall_policies("        set action accept", "        set action deny");
        let b = view(vec![
            cline("config firewall policy", 100, vec![0]),
            cline("    edit 2", 300, vec![0, 0]),
            cline("        set action deny", 301, vec![0, 0, 0]),
            cline("    next", 302, vec![0, 0, 1]),
            cline("    edit 1", 200, vec![0, 1]),
            cline("        set action accept", 201, vec![0, 1, 0]),
            cline("    next", 202, vec![0, 1, 1]),
            cline("end", 101, vec![0, 2]),
        ]);

        for policy in [OrderPolicy::Unordered, OrderPolicy::KeyedStable] {
            let result = diff_views(&a, &b, &default_policy(policy)).unwrap();
            assert!(result.edits.is_empty(), "{policy:?}: {:?}", result.edits);
        }
    }

    #[test]
    fn bodies_swapped_between_reordered_root_blocks_are_reported() {
        let a = view(vec![
            cline("interface Gi1", 100, vec![0]),
            cline(" shutdown", 101, vec![0, 0]),
            cline("interface Gi2", 200, vec![1]),
            cline(" no shutdown", 202, vec![1, 0]),
            cline("interface Gi3", 300, vec![2]),
            cline(" mtu 9000", 301, vec![2, 0]),
        ]);
        let b = view(vec![
            cline("interface Gi3", 300, vec![0]),
            cline(" mtu 9000", 301, vec![0, 0]),
            cline("interface Gi2", 200, vec![1]),
            cline(" shutdown", 201, vec![1, 0]),
            cline("interface Gi1", 100, vec![2]),
            cline(" no shutdown", 102, vec![2, 0]),
        ]);

        for policy in [OrderPolicy::Unordered, OrderPolicy::KeyedStable] {
            let result = diff_views(&a, &b, &default_policy(policy)).unwrap();
            let mut texts = edit_texts(&result.edits);
            texts.sort_unstable();
            assert_eq!(
                texts,
                vec![" no shutdown", " no shutdown", " shutdown", " shutdown"],
                "{policy:?} must report both moved bodies: {:?}",
                result.edits
            );
            assert!(
                result.fallback_contexts.is_empty(),
                "{policy:?} paired every block by its header: {:?}",
                result.fallback_contexts
            );
        }
    }

    #[test]
    fn bodies_swapped_between_sibling_classes_are_reported() {
        let a = view(vec![
            cline("policy-map WAN", 100, vec![0]),
            cline(" class VOICE", 200, vec![0, 0]),
            cline("  priority percent 10", 201, vec![0, 0, 0]),
            cline(" class DATA", 300, vec![0, 1]),
            cline("  bandwidth percent 50", 301, vec![0, 1, 0]),
        ]);
        let b = view(vec![
            cline("policy-map WAN", 100, vec![0]),
            cline(" class VOICE", 200, vec![0, 0]),
            cline("  bandwidth percent 50", 202, vec![0, 0, 0]),
            cline(" class DATA", 300, vec![0, 1]),
            cline("  priority percent 10", 302, vec![0, 1, 0]),
        ]);

        for policy in [OrderPolicy::Unordered, OrderPolicy::KeyedStable] {
            let result = diff_views(&a, &b, &default_policy(policy)).unwrap();
            let mut texts = edit_texts(&result.edits);
            texts.sort_unstable();
            assert_eq!(
                texts,
                vec![
                    "  bandwidth percent 50",
                    "  bandwidth percent 50",
                    "  priority percent 10",
                    "  priority percent 10",
                ],
                "{policy:?}: {:?}",
                result.edits
            );
        }
    }

    #[test]
    fn ordered_override_is_honoured_below_a_non_ordered_parent() {
        let a = view(vec![
            cline("policy-map WAN", 100, vec![0]),
            cline(" class VOICE", 200, vec![0, 0]),
            cline("  police 8000", 201, vec![0, 0, 0]),
            cline("  priority", 202, vec![0, 0, 1]),
        ]);
        let b = view(vec![
            cline("policy-map WAN", 100, vec![0]),
            cline(" class VOICE", 200, vec![0, 0]),
            cline("  priority", 202, vec![0, 0, 0]),
            cline("  police 8000", 201, vec![0, 0, 1]),
        ]);

        for policy in [OrderPolicy::Unordered, OrderPolicy::KeyedStable] {
            let silent = diff_views(&a, &b, &default_policy(policy)).unwrap();
            assert!(silent.edits.is_empty(), "{policy:?}: {:?}", silent.edits);

            let options = DiffOptions::default().with_order_policy(OrderPolicyConfig {
                default: policy,
                overrides: vec![OrderPolicyOverride {
                    context_prefix: vec![0, 0],
                    policy: OrderPolicy::Ordered,
                }],
            });
            let result = diff_views(&a, &b, &options).unwrap();
            assert!(
                matches!(
                    &result.edits[..],
                    [Edit::Delete { .. }, Edit::Insert { .. }]
                ),
                "{policy:?} must report the reorder the override makes significant: {:?}",
                result.edits
            );
            assert_eq!(
                edit_texts(&result.edits),
                vec!["  police 8000", "  police 8000"]
            );
        }
    }

    fn repatched_interfaces(prefix: &[usize]) -> (ComparisonView, ComparisonView) {
        let at = |tail: &[usize]| [prefix, tail].concat();
        let parent =
            || (!prefix.is_empty()).then(|| cline("vrf definition X", 100, prefix.to_vec()));
        let a = parent().into_iter().chain([
            cline("interface Ethernet1", 200, at(&[0])),
            cline(" description srv1", 201, at(&[0, 0])),
            cline(" switchport access vlan 10", 202, at(&[0, 1])),
            cline("interface Ethernet2", 310, at(&[1])),
        ]);
        let b = parent().into_iter().chain([
            cline("interface Ethernet1", 210, at(&[0])),
            cline("interface Ethernet2", 300, at(&[1])),
            cline(" description srv1", 301, at(&[1, 0])),
            cline(" switchport access vlan 10", 302, at(&[1, 1])),
        ]);
        (view(a.collect()), view(b.collect()))
    }

    #[test]
    fn children_moved_to_a_sibling_that_was_a_leaf_are_reported_under_unordered() {
        for prefix in [&[][..], &[0]] {
            let (a, b) = repatched_interfaces(prefix);
            let result = diff_views(&a, &b, &default_policy(OrderPolicy::Unordered)).unwrap();
            let [
                Edit::Delete {
                    lines: deleted,
                    left_anchor: Some(left),
                    ..
                },
                Edit::Insert {
                    lines: inserted,
                    right_anchor: Some(right),
                    ..
                },
            ] = &result.edits[..]
            else {
                panic!(
                    "{prefix:?}: expected a delete and an insert, got {:?}",
                    result.edits
                );
            };
            let children = [" description srv1", " switchport access vlan 10"];
            assert_eq!(
                deleted.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
                children
            );
            assert_eq!(
                inserted.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(),
                children
            );
            assert_eq!(left.path, Path([prefix, &[0, 0]].concat()));
            assert_eq!(right.path, Path([prefix, &[1, 0]].concat()));
            assert!(
                result.fallback_contexts.is_empty(),
                "{:?}",
                result.fallback_contexts
            );
        }
    }

    #[test]
    fn a_block_pairs_with_a_block_before_a_leaf_of_its_header() {
        let a = view(vec![
            cline("vrf definition X", 100, vec![0]),
            cline(" interface Ethernet1", 200, vec![0, 0]),
            cline("  shutdown", 201, vec![0, 0, 0]),
        ]);
        let b = view(vec![
            cline("vrf definition X", 100, vec![0]),
            cline(" interface Ethernet1", 210, vec![0, 0]),
            cline(" interface Ethernet1", 200, vec![0, 1]),
            cline("  shutdown", 201, vec![0, 1, 0]),
        ]);

        let result = diff_views(&a, &b, &default_policy(OrderPolicy::Unordered)).unwrap();
        assert_eq!(edit_texts(&result.edits), vec![" interface Ethernet1"]);
        assert!(matches!(&result.edits[..], [Edit::Insert { .. }]));
    }

    #[test]
    fn a_renamed_child_block_is_reported_whole_only_under_unordered() {
        let a = view(vec![
            cline("vrf definition X", 100, vec![0]),
            cline(" interface Ethernet1", 200, vec![0, 0]),
            cline("  shutdown", 201, vec![0, 0, 0]),
        ]);
        let b = view(vec![
            cline("vrf definition X", 100, vec![0]),
            cline(" interface Ethernet10", 210, vec![0, 0]),
            cline("  shutdown", 211, vec![0, 0, 0]),
        ]);

        let result = diff_views(&a, &b, &default_policy(OrderPolicy::Unordered)).unwrap();
        let [
            Edit::Delete { lines: deleted, .. },
            Edit::Insert {
                lines: inserted, ..
            },
        ] = &result.edits[..]
        else {
            panic!("expected a delete and an insert, got {:?}", result.edits);
        };
        let texts = |lines: &[DiffLine]| lines.iter().map(|l| l.text.clone()).collect::<Vec<_>>();
        assert_eq!(texts(deleted), [" interface Ethernet1", "  shutdown"]);
        assert_eq!(texts(inserted), [" interface Ethernet10", "  shutdown"]);

        let ordered = diff_views(&a, &b, &default_policy(OrderPolicy::Ordered)).unwrap();
        assert!(
            matches!(&ordered.edits[..], [Edit::Replace { .. }]),
            "{:?}",
            ordered.edits
        );
        let keyed = diff_views(&a, &b, &default_policy(OrderPolicy::KeyedStable)).unwrap();
        assert_eq!(keyed.edits.len(), 4, "{:?}", keyed.edits);
    }

    #[test]
    fn unordered_pairs_siblings_on_header_text_not_their_shared_key() {
        let a = view(vec![
            cline("parameter-map PM", 100, vec![0]),
            cline(" class-map type inspect match-any CM-A", 500, vec![0, 0]),
            cline("  match protocol http", 501, vec![0, 0, 0]),
            cline(" class-map type inspect match-any CM-B", 500, vec![0, 1]),
            cline("  match protocol ftp", 502, vec![0, 1, 0]),
        ]);
        let b = view(vec![
            cline("parameter-map PM", 100, vec![0]),
            cline(" class-map type inspect match-any CM-B", 500, vec![0, 0]),
            cline("  match protocol sftp", 503, vec![0, 0, 0]),
            cline(" class-map type inspect match-any CM-A", 500, vec![0, 1]),
            cline("  match protocol https", 504, vec![0, 1, 0]),
        ]);

        let result = diff_views(&a, &b, &default_policy(OrderPolicy::Unordered)).unwrap();
        let mut texts = edit_texts(&result.edits);
        texts.sort_unstable();
        assert_eq!(
            texts,
            vec![
                "  match protocol ftp",
                "  match protocol http",
                "  match protocol https",
                "  match protocol sftp",
            ],
            "{:?}",
            result.edits
        );
    }

    #[test]
    fn keyed_stable_pairs_siblings_on_their_key_not_header_text() {
        let policy = |header: &str, first: (&str, u64), second: (&str, u64)| {
            view(vec![
                cline("config firewall policy", 100, vec![0]),
                cline(header, 200, vec![0, 0]),
                cline(first.0, first.1, vec![0, 0, 0]),
                cline(second.0, second.1, vec![0, 0, 1]),
                cline("    next", 203, vec![0, 0, 2]),
                cline("end", 101, vec![0, 1]),
            ])
        };
        let src = ("        set srcintf port1", 201);
        let dst = ("        set dstintf port2", 202);
        let a = policy("    edit \"1\"", src, dst);
        let b = policy("    edit 1", dst, src);
        let options = DiffOptions::default().with_order_policy(OrderPolicyConfig {
            default: OrderPolicy::KeyedStable,
            overrides: vec![OrderPolicyOverride {
                context_prefix: vec![0, 0],
                policy: OrderPolicy::Ordered,
            }],
        });

        let result = diff_views(&a, &b, &options).unwrap();
        assert!(
            matches!(
                &result.edits[..],
                [
                    Edit::Replace { .. },
                    Edit::Insert { .. },
                    Edit::Delete { .. }
                ]
            ),
            "the header change and the reorder the override makes significant: {:?}",
            result.edits
        );
    }

    const ROUTE_1: &str = "ip route 10.0.0.0 255.0.0.0 192.0.2.1";
    const ROUTE_2: &str = "ip route 10.0.0.0 255.0.0.0 192.0.2.2";
    const ROUTE_3: &str = "ip route 10.0.0.0 255.0.0.0 192.0.2.3";
    const ROUTE_4: &str = "ip route 10.0.0.0 255.0.0.0 192.0.2.4";

    fn routes_after_hostname(first: &str, second: &str) -> ComparisonView {
        view(vec![
            cline("hostname r1", 100, vec![0]),
            cline(first, 200, vec![1]),
            cline(second, 200, vec![2]),
        ])
    }

    #[test]
    fn root_level_swap_of_lines_sharing_a_key_cancels_under_unordered() {
        let a = routes_after_hostname(ROUTE_1, ROUTE_2);
        let b = routes_after_hostname(ROUTE_2, ROUTE_1);

        let result = diff_views(&a, &b, &default_policy(OrderPolicy::Unordered)).unwrap();
        assert!(result.edits.is_empty(), "{:?}", result.edits);
        assert!(
            result.fallback_contexts.is_empty(),
            "{:?}",
            result.fallback_contexts
        );
    }

    #[test]
    fn root_level_blocks_sharing_a_header_cancel_when_swapped_under_unordered() {
        let families = |first: &str, second: &str| {
            view(vec![
                cline("address-family ipv4", 100, vec![0]),
                cline(first, 101, vec![0, 0]),
                cline("address-family ipv4", 100, vec![1]),
                cline(second, 102, vec![1, 0]),
            ])
        };
        let a = families(" neighbor 10.0.0.1 activate", " neighbor 10.0.0.2 activate");
        let b = families(" neighbor 10.0.0.2 activate", " neighbor 10.0.0.1 activate");

        let result = diff_views(&a, &b, &default_policy(OrderPolicy::Unordered)).unwrap();
        assert!(result.edits.is_empty(), "{:?}", result.edits);
    }

    #[test]
    fn unordered_root_records_no_fallback_for_its_unmatched_runs() {
        let a = view(vec![
            cline(ROUTE_1, 200, vec![0]),
            cline("hostname r1", 100, vec![1]),
            cline(ROUTE_2, 200, vec![2]),
            cline(ROUTE_4, 200, vec![3]),
        ]);
        let b = view(vec![
            cline("hostname r1", 100, vec![0]),
            cline(ROUTE_3, 200, vec![1]),
        ]);

        let result = diff_views(&a, &b, &default_policy(OrderPolicy::Unordered)).unwrap();
        let mut texts = edit_texts(&result.edits);
        texts.sort_unstable();
        assert_eq!(texts, vec![ROUTE_1, ROUTE_2, ROUTE_3, ROUTE_4]);
        assert!(result.fallback_contexts.is_empty());
    }

    #[test]
    fn root_policy_is_resolved_like_any_other_path() {
        let a = routes_after_hostname(ROUTE_1, ROUTE_2);
        let b = routes_after_hostname(ROUTE_2, ROUTE_1);
        let root_override = |default: OrderPolicy, policy: OrderPolicy| {
            DiffOptions::default().with_order_policy(OrderPolicyConfig {
                default,
                overrides: vec![OrderPolicyOverride {
                    context_prefix: Vec::new(),
                    policy,
                }],
            })
        };

        let unordered = root_override(OrderPolicy::Ordered, OrderPolicy::Unordered);
        let result = diff_views(&a, &b, &unordered).unwrap();
        assert!(result.edits.is_empty(), "{:?}", result.edits);

        let ordered = root_override(OrderPolicy::Unordered, OrderPolicy::Ordered);
        let result = diff_views(&a, &b, &ordered).unwrap();
        assert!(!result.edits.is_empty(), "the swap is drift under ordered");
    }

    #[test]
    fn diff_views_segment_replacement_uses_fallback() {
        let a = view(vec![
            cline("interface Eth1", 100, vec![0]),
            cline("  description a", 101, vec![0, 0]),
        ]);
        let b = view(vec![
            cline("router bgp 65000", 200, vec![0]),
            cline("  neighbor 10.0.0.1", 201, vec![0, 0]),
        ]);
        let result = diff_views(&a, &b, &default_options()).unwrap();
        assert!(result.fallback_contexts.is_empty());
        let mut texts = edit_texts(&result.edits);
        texts.sort_unstable();
        assert_eq!(
            texts,
            vec![
                "  description a",
                "  neighbor 10.0.0.1",
                "interface Eth1",
                "router bgp 65000",
            ]
        );
    }

    #[test]
    fn fallback_delete_only_emits_deletes() {
        // side A has a block; side B is empty.  all segments are deleted,
        // triggering the fallback with only deletions.
        let a = view(vec![
            cline("interface Eth1", 100, vec![0]),
            cline("  description a", 101, vec![0, 0]),
        ]);
        let b = view(vec![]);
        let result = diff_views(&a, &b, &default_options()).unwrap();
        assert!(!result.edits.is_empty());
        assert!(
            result
                .edits
                .iter()
                .all(|e| matches!(e, Edit::Delete { .. })),
            "delete-only fallback should produce only Delete edits"
        );
        assert!(
            result.fallback_contexts.is_empty(),
            "a pure delete pairs nothing"
        );
        assert_eq!(
            edit_texts(&result.edits),
            vec!["interface Eth1", "  description a"]
        );
    }

    #[test]
    fn fallback_insert_only_emits_inserts() {
        // side A is empty; side B has a block.  all segments are inserted,
        // triggering the fallback with only insertions.
        let a = view(vec![]);
        let b = view(vec![
            cline("router bgp 65000", 200, vec![0]),
            cline("  neighbor 10.0.0.1", 201, vec![0, 0]),
        ]);
        let result = diff_views(&a, &b, &default_options()).unwrap();
        assert!(!result.edits.is_empty());
        assert!(
            result
                .edits
                .iter()
                .all(|e| matches!(e, Edit::Insert { .. })),
            "insert-only fallback should produce only Insert edits"
        );
        assert!(
            result.fallback_contexts.is_empty(),
            "a pure insert pairs nothing"
        );
        assert_eq!(
            edit_texts(&result.edits),
            vec!["router bgp 65000", "  neighbor 10.0.0.1"]
        );
    }

    #[test]
    fn fallback_multiple_segments_flushed_together() {
        // both sides have multiple unrelated segments — none of the segment
        // keys match, so all segments accumulate as pending and are flushed
        // together at the end via the fallback path.
        let a = view(vec![
            cline("interface Eth1", 100, vec![0]),
            cline("  description a", 101, vec![0, 0]),
            cline("interface Eth2", 300, vec![1]),
            cline("  description b", 301, vec![1, 0]),
        ]);
        let b = view(vec![
            cline("router bgp 65000", 200, vec![0]),
            cline("  neighbor 10.0.0.1", 201, vec![0, 0]),
            cline("router ospf 1", 400, vec![1]),
            cline("  network 10.0.0.0/24", 401, vec![1, 0]),
        ]);
        let result = diff_views(&a, &b, &default_options()).unwrap();
        assert!(!result.edits.is_empty());
        assert!(
            result.fallback_contexts.is_empty(),
            "the replaced segments share no line"
        );
        // the fallback flattens all pending segments into lines before
        // diffing, so we should see individual line-level edits.
        let total_edit_lines: usize = result
            .edits
            .iter()
            .map(|e| match e {
                Edit::Delete { lines, .. } => lines.len(),
                Edit::Insert { lines, .. } => lines.len(),
                Edit::Replace {
                    old_lines,
                    new_lines,
                    ..
                } => old_lines.len() + new_lines.len(),
            })
            .sum();
        assert_eq!(
            total_edit_lines, 8,
            "fallback should produce line-level edits"
        );
    }

    #[test]
    fn fallback_flushed_before_equal_segment() {
        // A has [block-X, block-Y], B has [block-Z, block-Y].
        // block-Z is unrelated to block-X (different keys) so X→Delete and
        // Z→Insert accumulate.  when block-Y matches (Equal), the pending
        // segments must be flushed via fallback before the Equal is processed.
        let a = view(vec![
            cline("interface Eth1", 100, vec![0]),
            cline("  description a", 101, vec![0, 0]),
            cline("hostname router1", 500, vec![1]),
        ]);
        let b = view(vec![
            cline("router bgp 65000", 200, vec![0]),
            cline("  neighbor 10.0.0.1", 201, vec![0, 0]),
            cline("hostname router1", 500, vec![1]),
        ]);
        let result = diff_views(&a, &b, &default_options()).unwrap();
        assert!(
            result.fallback_contexts.is_empty(),
            "the flushed segments share no line"
        );
        // the shared segment (hostname) should not appear in edits.
        let all_edit_texts: Vec<&str> = result
            .edits
            .iter()
            .flat_map(|e| match e {
                Edit::Delete { lines, .. } => {
                    lines.iter().map(|l| l.text.as_str()).collect::<Vec<&str>>()
                }
                Edit::Insert { lines, .. } => {
                    lines.iter().map(|l| l.text.as_str()).collect::<Vec<&str>>()
                }
                Edit::Replace {
                    old_lines,
                    new_lines,
                    ..
                } => old_lines
                    .iter()
                    .chain(new_lines.iter())
                    .map(|l| l.text.as_str())
                    .collect::<Vec<&str>>(),
            })
            .collect();
        assert!(
            !all_edit_texts.contains(&"hostname router1"),
            "shared segment should not appear in edits"
        );
    }

    #[test]
    fn fallback_not_triggered_when_segments_match() {
        // when all segments match, no fallback should be invoked.
        let a = view(vec![
            cline("interface Eth1", 100, vec![0]),
            cline("  description old", 101, vec![0, 0]),
        ]);
        let b = view(vec![
            cline("interface Eth1", 100, vec![0]),
            cline("  description new", 201, vec![0, 0]),
        ]);
        let result = diff_views(&a, &b, &default_options()).unwrap();
        assert!(
            result.fallback_contexts.is_empty(),
            "matching segment headers should use child diffing, not fallback"
        );
    }

    fn edit_shape(edit: &Edit) -> (&'static str, Vec<&str>) {
        match edit {
            Edit::Insert { lines, .. } => {
                ("insert", lines.iter().map(|l| l.text.as_str()).collect())
            }
            Edit::Delete { lines, .. } => {
                ("delete", lines.iter().map(|l| l.text.as_str()).collect())
            }
            Edit::Replace {
                old_lines,
                new_lines,
                ..
            } => (
                "replace",
                old_lines
                    .iter()
                    .chain(new_lines.iter())
                    .map(|l| l.text.as_str())
                    .collect(),
            ),
        }
    }

    #[test]
    fn line_diff_cases() {
        use OrderPolicy::{KeyedStable, Ordered, Unordered};
        let pair = vec![
            cline("  description uplink", 10, vec![0, 0]),
            cline("  mtu 9000", 20, vec![0, 1]),
        ];
        let old = vec![cline("  description old", 10, vec![0, 0])];
        let new = vec![cline("  description new", 20, vec![0, 0])];
        let mtu = vec![cline("  mtu 9000", 10, vec![0, 0])];
        let mtu_shut = vec![
            cline("  mtu 9000", 10, vec![0, 0]),
            cline("  no shutdown", 20, vec![0, 1]),
        ];
        let cases = vec![
            (Ordered, &pair, &pair, vec![]),
            (
                Ordered,
                &old,
                &new,
                vec![("replace", vec!["  description old", "  description new"])],
            ),
            (
                Ordered,
                &mtu,
                &mtu_shut,
                vec![("insert", vec!["  no shutdown"])],
            ),
            (
                Ordered,
                &mtu_shut,
                &mtu,
                vec![("delete", vec!["  no shutdown"])],
            ),
            (
                Unordered,
                &mtu,
                &mtu_shut,
                vec![("insert", vec!["  no shutdown"])],
            ),
            (
                Unordered,
                &mtu_shut,
                &mtu,
                vec![("delete", vec!["  no shutdown"])],
            ),
            // two key buckets: the old line is deleted, the new one inserted.
            (
                KeyedStable,
                &old,
                &new,
                vec![
                    ("delete", vec!["  description old"]),
                    ("insert", vec!["  description new"]),
                ],
            ),
        ];
        for (policy, a, b, expected) in cases {
            let edits = line_diff(a, b, policy, Level::top()).unwrap();
            let shapes: Vec<_> = edits.iter().map(edit_shape).collect();
            assert_eq!(shapes, expected, "{policy:?}: {a:?} -> {b:?}");
        }
    }

    #[test]
    fn line_diff_keyed_stable_emits_per_key_edits() {
        let a = vec![
            cline("  set allowaccess ping", 10, vec![0, 0]),
            cline("  set hostname old", 20, vec![0, 1]),
        ];
        let b = vec![
            cline("  set allowaccess https", 10, vec![0, 0]),
            cline("  set hostname new", 20, vec![0, 1]),
        ];
        let edits = line_diff(&a, &b, OrderPolicy::KeyedStable, Level::top()).unwrap();
        assert_eq!(edits.len(), 2);
        for edit in &edits {
            match edit {
                Edit::Replace {
                    old_lines,
                    new_lines,
                    ..
                } => {
                    assert_eq!(old_lines.len(), 1);
                    assert_eq!(new_lines.len(), 1);
                }
                _ => panic!("expected per-key Replace edits"),
            }
        }
    }

    // each test runs the same input through all three policies and asserts the
    // different outcomes side by side.  these complement the per-policy tests
    // above by showing *when* the policies diverge on identical data.

    #[test]
    fn same_content_key_different_text_diverges_across_all_three_policies() {
        // two lines whose content_key matches (simulating dialect key_hints like
        // FortiOS `set hostname`) but whose normalized text differs.
        //
        // Ordered sees matching content_keys → SES emits Equal → a Replace per pair.
        // Unordered hashes normalized text → distinct buckets → Delete + Insert.
        // KeyedStable buckets by content_key → paired → text differs → Replace.
        let a = vec![
            cline("  set hostname old", 10, vec![0, 0]),
            cline("  set allowaccess ping", 20, vec![0, 1]),
        ];
        let b = vec![
            cline("  set hostname new", 10, vec![0, 0]),
            cline("  set allowaccess https", 20, vec![0, 1]),
        ];

        // Ordered: content_keys [10, 20] == [10, 20] → matched, each text change a Replace.
        let ordered = line_diff(&a, &b, OrderPolicy::Ordered, Level::top()).unwrap();
        assert_eq!(ordered.len(), 2);
        assert!(ordered.iter().all(|e| matches!(e, Edit::Replace { .. })));

        // Unordered: four distinct text hashes → 2 Delete + 2 Insert.
        let unordered = line_diff(&a, &b, OrderPolicy::Unordered, Level::top()).unwrap();
        assert_eq!(unordered.len(), 4);
        assert_eq!(
            unordered
                .iter()
                .filter(|e| matches!(e, Edit::Delete { .. }))
                .count(),
            2
        );
        assert_eq!(
            unordered
                .iter()
                .filter(|e| matches!(e, Edit::Insert { .. }))
                .count(),
            2
        );

        // KeyedStable: two content_key buckets, each with a text mismatch → 2 Replace.
        let keyed = line_diff(&a, &b, OrderPolicy::KeyedStable, Level::top()).unwrap();
        assert_eq!(keyed.len(), 2);
        for edit in &keyed {
            assert!(
                matches!(edit, Edit::Replace { .. }),
                "KeyedStable pairs by content_key and detects text change as Replace"
            );
        }
    }

    #[test]
    fn reorder_plus_value_change_diverges_across_all_three_policies() {
        // lines are reordered AND one line's text changes (same content_key).
        //
        // Ordered sees key sequence [10, 20] vs [20, 10] → reorder edits.
        // Unordered ignores order, only sees the text change → Delete + Insert.
        // KeyedStable ignores order, pairs by key, detects text diff → Replace.
        let a = vec![
            cline("  set hostname old", 10, vec![0, 0]),
            cline("  set allowaccess ping", 20, vec![0, 1]),
        ];
        let b = vec![
            cline("  set allowaccess ping", 20, vec![0, 0]),
            cline("  set hostname new", 10, vec![0, 1]),
        ];

        // Ordered: reordering detected — at least one edit.
        let ordered = line_diff(&a, &b, OrderPolicy::Ordered, Level::top()).unwrap();
        assert!(!ordered.is_empty(), "Ordered treats reordering as a change");

        // Unordered: "set allowaccess ping" matches by text hash.
        // "set hostname old" → Delete, "set hostname new" → Insert.
        let unordered = line_diff(&a, &b, OrderPolicy::Unordered, Level::top()).unwrap();
        assert_eq!(unordered.len(), 2);
        assert!(
            unordered.iter().any(|e| matches!(e, Edit::Delete { .. })),
            "Unordered emits Delete for the removed text"
        );
        assert!(
            unordered.iter().any(|e| matches!(e, Edit::Insert { .. })),
            "Unordered emits Insert for the new text"
        );

        // KeyedStable: "set allowaccess ping" matches by content_key 20.
        // content_key 10 paired, text differs → single Replace.
        let keyed = line_diff(&a, &b, OrderPolicy::KeyedStable, Level::top()).unwrap();
        assert_eq!(keyed.len(), 1);
        assert!(
            matches!(keyed[0], Edit::Replace { .. }),
            "KeyedStable pairs the changed line by key and emits Replace"
        );
    }

    #[test]
    fn pure_reorder_only_ordered_reports_change() {
        // identical content in different order.  Ordered is the only policy
        // that treats this as a change.
        let a = vec![
            cline("  description uplink", 10, vec![0, 0]),
            cline("  mtu 9000", 20, vec![0, 1]),
            cline("  no shutdown", 30, vec![0, 2]),
        ];
        let b = vec![
            cline("  no shutdown", 30, vec![0, 0]),
            cline("  description uplink", 10, vec![0, 1]),
            cline("  mtu 9000", 20, vec![0, 2]),
        ];

        let ordered = line_diff(&a, &b, OrderPolicy::Ordered, Level::top()).unwrap();
        let unordered = line_diff(&a, &b, OrderPolicy::Unordered, Level::top()).unwrap();
        let keyed = line_diff(&a, &b, OrderPolicy::KeyedStable, Level::top()).unwrap();

        assert!(!ordered.is_empty(), "Ordered detects the reorder");
        assert!(unordered.is_empty(), "Unordered ignores order");
        assert!(keyed.is_empty(), "KeyedStable ignores order");
    }

    #[test]
    fn finalize_chunked_edits_only_inserts() {
        let inserts = vec![DiffLine {
            content_key: 1,
            occurrence_key: 1,
            text: "added".into(),
            path: Path(vec![0]),
            span: span(0),
        }];
        let result = finalize_chunked_edits(vec![], inserts, Level::top());
        assert_eq!(result.len(), 1);
        assert!(matches!(result[0], Edit::Insert { .. }));
    }

    #[test]
    fn finalize_edit_both_empty_is_none() {
        assert!(finalize_edit(vec![], vec![], Level::top()).is_none());
    }

    #[test]
    fn finalize_edit_preserves_input_order() {
        // the ordered path passes lines already in diff order, so the shared
        // helper must report them as given rather than sorting.
        let deletes = vec![dline("second", 20, 1), dline("first", 10, 0)];
        let inserts = vec![dline("fourth", 40, 3), dline("third", 30, 2)];

        let Some(Edit::Replace {
            old_lines,
            new_lines,
            left_anchor,
            right_anchor,
            ..
        }) = finalize_edit(deletes, inserts, Level::top())
        else {
            panic!("both sides non-empty yields Replace");
        };

        assert_eq!(old_lines[0].text, "second");
        assert_eq!(new_lines[0].text, "fourth");
        assert_eq!(left_anchor.unwrap().span, span(1));
        assert_eq!(right_anchor.unwrap().span, span(3));
    }

    #[test]
    fn finalize_chunked_edits_sorts_its_own_input() {
        let deletes = vec![dline("second", 20, 1), dline("first", 10, 0)];
        let result = finalize_chunked_edits(deletes, vec![], Level::top());

        let [
            Edit::Delete {
                lines, left_anchor, ..
            },
        ] = &result[..]
        else {
            panic!("deletes only yields Delete");
        };

        assert_eq!(lines[0].text, "first");
        assert_eq!(left_anchor.clone().unwrap().span, span(0));
    }
}
