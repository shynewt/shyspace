//! A page update must cost memory and work in proportion to its size, even
//! when it is made of many tiny text pieces that yrs splits or joins (#185).
//! Work is counted inside yrs rather than timed, so a busy machine can't
//! fail these tests (#294). Lives in its own test binary because it measures
//! the whole process's memory.

use std::sync::{Mutex, PoisonError};

use shy_core::pages::{PageMerge, merge, read};
use yrs::cost_counters::{self, Costs};

/// Tests here run one at a time, so the memory test measures only its own
/// work. A failed test leaves the lock poisoned, which doesn't matter to the
/// next.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

const CLIENT: u64 = 7;

fn var(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8 & 0x7f) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

/// Pieces of `text` for one client, in Yjs's v1 encoding. The first starts
/// the page text; `origins(clock)` names the left and right neighbours of
/// every later one.
fn typed_pieces(count: u64, text: &[u8], origins: impl Fn(u64) -> (Option<u64>, Option<u64>)) -> Vec<u8> {
    let mut update = vec![1];
    var(&mut update, count);
    var(&mut update, CLIENT);
    var(&mut update, 0);
    update.extend_from_slice(&[4, 1, 7]);
    update.extend_from_slice(b"content");
    var(&mut update, text.len() as u64);
    update.extend_from_slice(text);
    for piece in 1..count {
        let (origin, right_origin) = origins(piece * text.len() as u64);
        update.push(4 | origin.map_or(0, |_| 0x80) | right_origin.map_or(0, |_| 0x40));
        for neighbour in [origin, right_origin].into_iter().flatten() {
            var(&mut update, CLIENT);
            var(&mut update, neighbour);
        }
        var(&mut update, text.len() as u64);
        update.extend_from_slice(text);
    }
    update.push(0);
    update
}

fn one_character_pieces(count: u64, origins: impl Fn(u64) -> (u64, Option<u64>)) -> Vec<u8> {
    typed_pieces(count, b"a", |clock| {
        let (origin, right_origin) = origins(clock);
        (Some(origin), right_origin)
    })
}

/// An update deleting the client's characters in `ranges` (start, length).
fn deleting(ranges: &[(u64, u64)]) -> Vec<u8> {
    let mut update = vec![0, 1];
    var(&mut update, CLIENT);
    var(&mut update, ranges.len() as u64);
    for &(start, length) in ranges {
        var(&mut update, start);
        var(&mut update, length);
    }
    update
}

/// The most memory the process held in RAM since the last reset, in bytes.
#[cfg(target_os = "linux")]
fn peak_resident_bytes() -> usize {
    let status = std::fs::read_to_string("/proc/self/status").expect("Linux reports memory use");
    let kilobytes = status
        .lines()
        .find_map(|line| line.strip_prefix("VmHWM:"))
        .and_then(|value| value.trim().strip_suffix("kB"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .expect("the status has a VmHWM line in kB");
    kilobytes << 10
}

#[cfg(target_os = "linux")]
fn reset_peak_resident_bytes() {
    std::fs::write("/proc/self/clear_refs", "5").expect("Linux resets the peak on request");
}

#[cfg(target_os = "linux")]
#[test]
fn a_long_run_of_typed_pieces_merges_in_linear_memory() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let pieces = 40_000;
    let typed_one_after_another = one_character_pieces(pieces, |clock| (clock - 1, None));

    reset_peak_resident_bytes();
    let before = peak_resident_bytes();
    let state = merge(None, &typed_one_after_another, CLIENT).expect("the update is accepted");
    let grown = peak_resident_bytes().saturating_sub(before);

    // yrs 0.28.1 needed about 0.9 GB here: every join copied all the text
    // joined so far.
    assert!(grown < 64 << 20, "grew by {} MB", grown >> 20);
    assert_eq!(read(Some(&state)).expect("the page reads").len(), pieces as usize);
}

/// `update` (from [`one_character_pieces`]) also deleting the client's
/// pieces in `clocks`.
fn deleting_own_pieces(mut update: Vec<u8>, clocks: std::ops::Range<u64>) -> Vec<u8> {
    update.pop();
    update.push(1);
    var(&mut update, CLIENT);
    update.push(1);
    var(&mut update, clocks.start);
    var(&mut update, clocks.end - clocks.start);
    update
}

/// The work merging `update` into `page` takes, after checking that the page
/// then has `characters` characters.
fn cost_to_merge(page: Option<&[u8]>, update: &[u8], characters: u64) -> Costs {
    cost_counters::take();
    let state = merge(page, update, CLIENT).expect("the update is accepted");
    let costs = cost_counters::take();
    assert_eq!(
        read(Some(&state)).expect("the page reads").len(),
        characters as usize
    );
    costs
}

/// Checks that `costs` grow at most in proportion to `size`, the number of
/// pieces or characters involved. The patched yrs stays within a few times
/// `size`; the versions these tests guard against did work in proportion to
/// its square.
fn assert_linear(costs: Costs, size: u64) {
    assert!(
        costs.pieces_moved <= 4 * size && costs.content_copied <= 4 * size,
        "{costs:?} for {size} pieces or characters"
    );
}

#[test]
fn many_short_runs_of_pieces_merge_in_linear_time() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let pieces = 360_001;
    // Pairs of pieces, each pair typed right after the first piece, so the
    // two in a pair join but pairs don't.
    let joining_pairs = one_character_pieces(pieces, |clock| {
        let pair_start = clock - (clock - 1) % 2;
        let previous_pair = (pair_start > 1).then(|| pair_start - 2);
        if clock == pair_start {
            (0, previous_pair)
        } else {
            (pair_start, previous_pair)
        }
    });
    assert!(joining_pairs.len() < 4_000_000, "fits in one page op");

    // yrs 0.28.1 shifted the rest of the client's piece list after every
    // join.
    assert_linear(cost_to_merge(None, &joining_pairs, pieces), pieces);
}

#[test]
fn pieces_typed_and_deleted_in_one_update_merge_in_linear_time() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let typed = 200_000;
    let pieces = 2 * typed;
    // A run typed one after another, then pieces each typed right after the
    // run, which don't join with anything.
    let kept = one_character_pieces(pieces, |clock| match clock < typed {
        true => (clock - 1, None),
        false => (typed - 1, (clock > typed).then(|| clock - 1)),
    });
    let run_deleted = deleting_own_pieces(kept, 0..typed);
    assert!(run_deleted.len() < 4_000_000, "fits in one page op");

    // yrs 0.28.1 joined the deleted pieces one pair at a time, shifting the
    // rest of the client's piece list after each.
    assert_linear(cost_to_merge(None, &run_deleted, pieces - typed), pieces);
}

#[test]
fn deletions_that_split_many_pieces_merge_in_linear_time() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let pieces = 280_000;
    // Two characters each, each typed at the start of the page, so none join.
    let typed = typed_pieces(pieces, b"ab", |clock| (None, Some(clock - 2)));
    let page = merge(None, &typed, CLIENT).expect("the update is accepted");
    let deletions = 100_000;
    // One character of every other piece, so each deletion splits a piece.
    let splitting = deleting(&(0..deletions).map(|piece| (4 * piece + 1, 1)).collect::<Vec<_>>());

    // yrs 0.28.1 shifted the rest of the client's piece list after every
    // split.
    let costs = cost_to_merge(Some(&page), &splitting, 2 * pieces - deletions);
    assert_linear(costs, pieces);
}

#[test]
fn deletions_inside_one_long_piece_merge_in_linear_time() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let deletions = 40_000;
    let characters = deletions * 50;
    let pasted = typed_pieces(1, &vec![b'a'; characters as usize], |_| (None, None));
    let page = merge(None, &pasted, CLIENT).expect("the update is accepted");
    // One character inside every stretch of 50.
    let ranges: Vec<(u64, u64)> = (0..deletions).map(|stretch| (stretch * 50 + 1, 1)).collect();

    // yrs 0.28.1 copied the rest of the piece's text at every split.
    let costs = cost_to_merge(Some(&page), &deleting(&ranges), characters - deletions);
    assert_linear(costs, characters);
}

/// One piece of `text` for the client, starting at `clock` and typed at the
/// start of the page, whose first piece starts at `first_clock`.
fn piece_typed_at_start(clock: u64, first_clock: u64, text: &[u8]) -> Vec<u8> {
    let mut update = vec![1, 1];
    var(&mut update, CLIENT);
    var(&mut update, clock);
    update.push(0x44);
    var(&mut update, CLIENT);
    var(&mut update, first_clock);
    var(&mut update, text.len() as u64);
    update.extend_from_slice(text);
    update.push(0);
    update
}

#[test]
fn small_deletions_cost_nothing_for_text_they_leave_alone() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let edits = 1_000;
    let short = typed_pieces(1, &vec![b'a'; 3 * edits], |_| (None, None));
    let long = piece_typed_at_start(3 * edits as u64, 0, &vec![b'b'; 500_000]);
    // Each takes out one character of the short piece, splitting it twice.
    let deletions: Vec<Vec<u8>> = (0..edits as u64)
        .map(|edit| deleting(&[(3 * edit + 1, 1)]))
        .collect();
    let cost_to_replay = |with_long_piece: bool| {
        let mut replay = PageMerge::default();
        replay.add(&short, CLIENT).expect("the update is accepted");
        if with_long_piece {
            replay.add(&long, CLIENT).expect("the update is accepted");
        }
        cost_counters::take();
        for deletion in &deletions {
            replay.add(deletion, CLIENT).expect("the update is accepted");
        }
        cost_counters::take()
    };

    let with_long_piece = cost_to_replay(true);
    let without = cost_to_replay(false);

    // An earlier version of the patched yrs copied every piece after the
    // first split, split or not. Now the long piece only moves along one
    // place at each of the two splits per edit.
    assert!(
        with_long_piece.content_copied == without.content_copied
            && with_long_piece.pieces_moved <= without.pieces_moved + 2 * edits as u64,
        "{with_long_piece:?} with a long piece after them, {without:?} without"
    );
}
