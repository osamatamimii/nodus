//! The owner's review (spec 25, part 4, CONS-080…CONS-091): how a
//! consultant learns. Each consultation that gets an answer is logged in the
//! consultant's folder (`log.jsonl`), and a settled one's closing block puts
//! its lessons and assumptions on the consultant's To review list
//! (`review.json`), one line each, with where it came from. Its owner
//! accepts a line into `lessons.md`, corrects it (and can make a loose
//! ticket to fix the work that followed the wrong guess), or skips it.

use std::collections::HashMap;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::time::SystemTime;

use chrono::{Local, TimeZone as _};
use indexmap::IndexMap;
use nodus_domain::{
    BoardTicket, ConsultState, ConsultWeek, ConsultantCard, Event, LoggedConsult, Review, ReviewKind, ReviewLine,
    answer_points, consultant_title, js,
};
use nodus_transcripts::Answered;
use serde::{Deserialize, Serialize};

use crate::board::Board;
use crate::consultants::ConsultantError;
use crate::geometry::{GAP, Size, dock_rect, find_spot_beside};
use crate::notes::obstacles;
use crate::rails::NewTicket;

/// CONS-080: a consultant's log, beside its brain.
pub const LOG_FILE: &str = "log.jsonl";
/// CONS-081: its To review list.
pub const REVIEW_FILE: &str = "review.json";
/// CONS-003: the lines its owner accepted.
pub const LESSONS_FILE: &str = "lessons.md";
/// CONS-081: the most lines its To review list keeps; past it the oldest go.
pub const REVIEW_MAX: usize = 200;
/// CONS-091: how many recent consultations the review shows.
pub const RECENT: usize = 5;
/// CONS-080: a logged question is cut to this many characters.
const QUESTION_MAX: usize = 120;
/// CONS-090: a week, in ms.
const WEEK_MS: f64 = 7.0 * 24.0 * 3_600_000.0;

/// One line of `log.jsonl`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum LogLine {
    Consult(LoggedConsult),
    Reviewed(Reviewed),
}

/// What the owner did with a line (CONS-086…CONS-088), as the log keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Reviewed {
    pub at: f64,
    pub line: ReviewLine,
    pub outcome: Outcome,
    /// The line Correct wrote instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrote: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Outcome {
    Accepted,
    Corrected,
    Skipped,
}

/// A consultant's log as read: its consultations by key, a later line for
/// a key standing in for the earlier one, and its reviews, oldest first.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Log {
    pub consults: IndexMap<String, LoggedConsult>,
    pub reviewed: Vec<Reviewed>,
}

/// What a review did (CONS-086…CONS-088): the line, the line written into
/// `lessons.md` (none for Skip), and the ticket Correct made.
#[derive(Debug, Clone, PartialEq)]
pub struct ReviewDone {
    pub line: ReviewLine,
    pub wrote: Option<String>,
    pub ticket: Option<BoardTicket>,
}

/// The consultants' files are written one change at a time: a consultation
/// logged while the owner reviews never loses a line.
static WRITING: Mutex<()> = Mutex::new(());

/// Logs read, by path, with the length and time they were read at.
type LogCache = HashMap<PathBuf, (u64, Option<SystemTime>, Arc<Log>)>;
static LOGS: LazyLock<Mutex<LogCache>> = LazyLock::new(|| Mutex::new(HashMap::new()));

/// CONS-080: a consultant's log, read again only when its file changed.
pub fn read_log(dir: &Path) -> Arc<Log> {
    let path = dir.join(LOG_FILE);
    let Ok(meta) = std::fs::metadata(&path) else {
        return Arc::default();
    };
    let (len, modified) = (meta.len(), meta.modified().ok());
    let mut logs = LOGS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((l, m, log)) = logs.get(&path)
        && (*l, *m) == (len, modified)
    {
        return log.clone();
    }
    let log = Arc::new(parse_log(&std::fs::read_to_string(&path).unwrap_or_default()));
    logs.insert(path, (len, modified, log.clone()));
    log
}

/// The log's lines, each read on its own: one this version can't read is
/// left out.
fn parse_log(text: &str) -> Log {
    let mut log = Log::default();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        match serde_json::from_str::<LogLine>(line) {
            Ok(LogLine::Consult(consult)) => {
                log.consults.insert(consult.key.clone(), consult);
            }
            Ok(LogLine::Reviewed(reviewed)) => log.reviewed.push(reviewed),
            Err(_) => {}
        }
    }
    log
}

fn append_log(dir: &Path, line: &LogLine) -> io::Result<()> {
    let text = serde_json::to_string(line).map_err(io::Error::other)?;
    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(LOG_FILE))?;
    file.write_all(format!("{text}\n").as_bytes())
}

/// CONS-081: a consultant's To review list; none when it has no file, or
/// one this version can't read.
pub fn read_review(dir: &Path) -> Vec<ReviewLine> {
    std::fs::read_to_string(dir.join(REVIEW_FILE))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// Written whole, through a temporary file and a rename.
fn write_review(dir: &Path, lines: &[ReviewLine]) -> io::Result<()> {
    let text = serde_json::to_string_pretty(lines).map_err(io::Error::other)?;
    let tmp = dir.join(format!("{REVIEW_FILE}.{}.tmp", std::process::id()));
    std::fs::write(&tmp, format!("{text}\n"))?;
    std::fs::rename(&tmp, dir.join(REVIEW_FILE))
}

/// CONS-080: what an answer's points cite, shortened to a file's name:
/// `brain.md › Empty states` is `brain.md`, `docs/specs/15-motion.md
/// MOTION-036` is `15-motion.md`, `brain` is `brain.md`.
fn source_name(source: &str) -> Option<String> {
    let first = source
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';' | '›' | '>'))
        .find(|w| !w.is_empty())?;
    let first = first.trim_matches(|c: char| matches!(c, '.' | ':' | '`' | '"' | '“' | '”' | '(' | ')'));
    let name = first.rsplit('/').next().unwrap_or(first);
    if name.is_empty() {
        return None;
    }
    Some(match name.to_ascii_lowercase().as_str() {
        "brain" | "brain.md" => "brain.md".to_owned(),
        "lessons" | "lessons.md" => "lessons.md".to_owned(),
        _ => name.to_owned(),
    })
}

/// CONS-080: what a consultation's answers cite most, by [`source_name`];
/// the first cited on a tie.
pub fn main_source<'a>(answers: impl IntoIterator<Item = &'a str>) -> Option<String> {
    let mut counts: IndexMap<String, usize> = IndexMap::new();
    for answer in answers {
        for point in answer_points(answer) {
            if let Some(name) = point.source.as_deref().and_then(source_name) {
                *counts.entry(name).or_default() += 1;
            }
        }
    }
    let most = counts.values().copied().max()?;
    counts.into_iter().find(|(_, n)| *n == most).map(|(name, _)| name)
}

/// A line as one line: its line breaks spaces, trimmed.
fn one_line(text: &str) -> String {
    js::trim(&text.replace(['\r', '\n'], " ")).to_owned()
}

/// CONS-080: a question as the log keeps it: its first line, cut to 120.
fn question(ask: &str) -> String {
    let first = js::trim(ask).lines().next().unwrap_or_default().trim();
    if first.chars().count() <= QUESTION_MAX {
        return first.to_owned();
    }
    let cut: String = first.chars().take(QUESTION_MAX).collect();
    format!("{}…", cut.trim_end())
}

/// CONS-080, CONS-081: a consultation that got an answer, logged in the
/// consultant's folder `dir`, and a settled one's lines put on its To
/// review list: those of its rounds not taken before, each text once.
/// `session` is the asking session, `asker` its card's title. False when it
/// was logged already as it is (as when the app reads its transcript again
/// after starting).
pub fn record(dir: &Path, session: &str, asker: &str, answered: &Answered) -> io::Result<bool> {
    let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let consult = &answered.consult;
    let key = format!("{session}/{}", answered.id);
    let settled = consult.state() == ConsultState::Settled;
    let rounds = consult.rounds.len();
    let log = read_log(dir);
    let before = log.consults.get(&key);
    if before.is_some_and(|b| b.rounds == rounds && b.settled == settled) {
        return Ok(false);
    }
    let taken = before.map_or(0, |b| b.taken).min(rounds);
    let mut added: Vec<ReviewLine> = Vec::new();
    if settled {
        let lines = |of: &[nodus_domain::ConsultRound]| -> Vec<(ReviewKind, String)> {
            of.iter()
                .filter_map(|r| r.closing.as_ref())
                .flat_map(|c| {
                    c.lessons
                        .iter()
                        .map(|l| (ReviewKind::Lesson, one_line(l)))
                        .chain(c.assumptions.iter().map(|a| (ReviewKind::Assumption, one_line(a))))
                })
                .filter(|(_, text)| !text.is_empty())
                .collect()
        };
        let earlier = lines(&consult.rounds[..taken]);
        for (kind, text) in lines(&consult.rounds[taken..]) {
            if earlier.iter().any(|(_, t)| *t == text) || added.iter().any(|l| l.text == text) {
                continue;
            }
            added.push(ReviewLine {
                id: uuid::Uuid::new_v4().to_string(),
                kind,
                text,
                consult: key.clone(),
                session: session.to_owned(),
                asker: asker.to_owned(),
                at: answered.at,
            });
        }
    }
    let entry = LoggedConsult {
        key,
        session: session.to_owned(),
        asker: asker.to_owned(),
        question: consult.rounds.first().map(|r| question(&r.ask)).unwrap_or_default(),
        at: answered.at,
        settled,
        assumptions: consult.assumptions(),
        source: main_source(consult.rounds.iter().filter_map(|r| r.answer.as_deref())),
        rounds,
        taken: if settled { rounds } else { taken },
    };
    append_log(dir, &LogLine::Consult(entry))?;
    if !added.is_empty() {
        let mut review = read_review(dir);
        review.extend(added);
        let over = review.len().saturating_sub(REVIEW_MAX);
        review.drain(..over);
        write_review(dir, &review)?;
    }
    Ok(true)
}

/// CONS-086: the day a lesson is written on, in local time: `2026-12-02`.
pub fn lesson_day(ms: f64) -> String {
    Local
        .timestamp_millis_opt(ms as i64)
        .single()
        .map(|d| d.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// CONS-086: a line added to `lessons.md` as its owner's lines are
/// (CONS-003): `- 2026-12-02: <text>`, on a line of its own.
fn add_lesson(dir: &Path, text: &str, now: f64) -> io::Result<()> {
    let path = dir.join(LESSONS_FILE);
    let old = std::fs::read_to_string(&path).unwrap_or_default();
    let mut line = String::new();
    if !old.is_empty() && !old.ends_with('\n') {
        line.push('\n');
    }
    line.push_str(&format!("- {}: {text}\n", lesson_day(now)));
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(line.as_bytes())
}

/// CONS-086…CONS-088: the owner's review of one line on the To review list
/// in the consultant's folder `dir`. Accept writes the line into
/// `lessons.md`, Correct the owner's line instead, and Skip nothing; each
/// takes it off the list and logs what was done. Gives the line and what
/// was written.
pub fn settle(dir: &Path, line_id: &str, review: &Review, now: f64) -> Result<ReviewDone, ConsultantError> {
    let _writing = WRITING.lock().unwrap_or_else(PoisonError::into_inner);
    let mut list = read_review(dir);
    let at = list
        .iter()
        .position(|l| l.id == line_id)
        .ok_or(ConsultantError::Reviewed)?;
    let (outcome, wrote) = match review {
        Review::Accept => (Outcome::Accepted, Some(list[at].text.clone())),
        Review::Correct { text, .. } => {
            let text = one_line(text);
            if text.is_empty() {
                return Err(ConsultantError::NoCorrection);
            }
            (Outcome::Corrected, Some(text))
        }
        Review::Skip => (Outcome::Skipped, None),
    };
    if let Some(text) = &wrote {
        add_lesson(dir, text, now)?;
    }
    let line = list.remove(at);
    write_review(dir, &list)?;
    append_log(
        dir,
        &LogLine::Reviewed(Reviewed {
            at: now,
            line: line.clone(),
            outcome,
            wrote: wrote.clone().filter(|_| outcome == Outcome::Corrected),
        }),
    )?;
    Ok(ReviewDone {
        line,
        wrote,
        ticket: None,
    })
}

/// CONS-090: a log's numbers over the seven days up to `now`.
pub fn week(log: &Log, now: f64) -> ConsultWeek {
    let this_week = |at: f64| now - WEEK_MS <= at && at <= now;
    let mut week = ConsultWeek::default();
    for consult in log.consults.values().filter(|c| this_week(c.at)) {
        week.consultations += 1;
        week.assumptions += consult.assumptions;
        if consult.settled && consult.assumptions == 0 {
            week.from_written += 1;
        }
    }
    week.lessons = log
        .reviewed
        .iter()
        .filter(|r| this_week(r.at) && r.outcome != Outcome::Skipped)
        .count();
    week
}

/// CONS-091: a log's last consultations, newest first.
pub fn recent(log: &Log) -> Vec<LoggedConsult> {
    let mut all: Vec<&LoggedConsult> = log.consults.values().collect();
    all.sort_by(|a, b| b.at.total_cmp(&a.at));
    all.into_iter().take(RECENT).cloned().collect()
}

/// CONS-087: the loose ticket Correct can make, to fix the work that
/// followed the wrong line.
pub fn fix_ticket(consultant: &str, line: &ReviewLine, corrected: &str) -> NewTicket {
    let title = consultant_title(consultant);
    let what = match line.kind {
        ReviewKind::Assumption => "guessed, with nothing written to go on",
        ReviewKind::Lesson => "proposed this lesson",
    };
    let mut ticket = NewTicket::from_you(&format!(
        "While {asker} worked, it consulted the {title} consultant, which {what}:\n“{original}”\n\nIts owner corrected it to:\n“{corrected}”\n\nFind the work {asker} did after that consultation that followed the first line, and change it to follow the corrected one. The corrected line is in {title}'s lessons now: consult {title} again if you need more.",
        asker = line.asker,
        original = line.text,
    ));
    ticket.title = Some(format!("Follow {title}'s correction in {}", line.asker));
    ticket.done_when = vec![format!(
        "What {} did after consulting {title} follows the corrected line",
        line.asker
    )];
    ticket
}

impl Board {
    /// CONS-080: the consultations that got an answer on this board, each
    /// with its asking session and that card's title, logged in their
    /// consultants' folders. A consultant whose folder is gone logs none.
    pub(crate) fn record_consultations(&self, project_id: &str, answered: &[(String, String, Answered)]) {
        let Some(folder) = self.consultants_folder(project_id) else {
            return;
        };
        for (session, asker, answer) in answered {
            let dir = folder.join(&answer.consult.consultant);
            if !dir.join("brain.md").is_file() {
                continue;
            }
            if let Err(err) = record(&dir, session, asker, answer) {
                tracing::warn!(
                    "[consultants] couldn’t log a consultation with {}: {err}",
                    answer.consult.consultant
                );
            }
        }
    }

    /// CONS-084, CONS-090, CONS-091: each card's To review list, this
    /// week's numbers and its recent consultations, from its folder.
    pub(crate) fn fill_reviews(&self, project_id: &str, cards: &mut [ConsultantCard]) {
        let Some(folder) = self.consultants_folder(project_id) else {
            return;
        };
        let now = self.now();
        for card in cards {
            let dir = folder.join(&card.name);
            let log = read_log(&dir);
            card.review = read_review(&dir);
            card.week = week(&log, now);
            card.recent = recent(&log);
        }
    }

    /// CONS-086…CONS-088 `consultants:review`: the owner's review of one of
    /// a consultant's lines to review. Correct with `ticket` also makes a
    /// loose ticket beside the consultant's card (CONS-087).
    pub fn review_consultant_line(
        &self,
        project_id: &str,
        id: &str,
        line_id: &str,
        review: &Review,
    ) -> Result<ReviewDone, ConsultantError> {
        let folder = self.consultants_folder(project_id).ok_or(ConsultantError::NotHere)?;
        let card = self.consultant(project_id, id).ok_or(ConsultantError::Gone)?;
        let dir = folder.join(&card.name);
        if !dir.join("brain.md").is_file() {
            return Err(ConsultantError::Gone);
        }
        let mut done = settle(&dir, line_id, review, self.now())?;
        if let (Review::Correct { ticket: true, .. }, Some(wrote)) = (review, &done.wrote) {
            let new = fix_ticket(&card.name, &done.line, wrote);
            let at = self.store.read(|state| {
                let board = state.board(project_id)?;
                let size = Size {
                    w: crate::rails::loose::CHIP_W,
                    h: crate::rails::loose::CHIP_H,
                };
                Some(find_spot_beside(
                    card.rect(),
                    size,
                    &obstacles(board, None),
                    Some(dock_rect(board.archive)),
                    GAP,
                ))
            });
            let at = at.unwrap_or(crate::geometry::Point { x: card.x, y: card.y });
            let made = self.add_loose_ticket(project_id, at, &new);
            self.events.emit(Event::BoardChanged {
                project_id: project_id.to_owned(),
            });
            // The lesson is written either way; the ticket's failure is said.
            done.ticket =
                Some(made.map_err(|err| {
                    ConsultantError::Failed(format!("Corrected, but couldn’t make the ticket: {err}"))
                })?);
            return Ok(done);
        }
        self.events.emit(Event::BoardChanged {
            project_id: project_id.to_owned(),
        });
        Ok(done)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nodus_domain::{Consult, ConsultRound};

    fn round(ask: &str, answer: &str) -> ConsultRound {
        let mut round = ConsultRound::asked(ask);
        round.set_answer(answer);
        round
    }

    fn answered(id: &str, at: f64, rounds: Vec<ConsultRound>) -> Answered {
        Answered {
            id: id.into(),
            at,
            consult: Consult {
                consultant: "ux".into(),
                rounds,
            },
        }
    }

    const FIRST: &str = "A button (brain.md › Empty states).\n\n<consultation>\nsettled: yes\nlesson: Every empty state offers the next step.\n</consultation>";
    const SECOND: &str = "A link in the sentence.\n\nAssumption: narrow sheets take links.\n\n<consultation>\nsettled: yes\nlesson: Every empty state offers the next step.\nassumption: Narrow sheets take links, not buttons.\n</consultation>";

    #[test]
    fn cons_080_081_a_settled_consultation_is_logged_and_its_lines_go_to_review() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let one = answered("t1", 1_000.0, vec![round("Empty state:\na button or text?", FIRST)]);
        assert!(record(dir, "s1", "T-61 Settings sheet", &one).unwrap());
        assert!(!record(dir, "s1", "T-61 Settings sheet", &one).unwrap(), "logged once");
        let review = read_review(dir);
        assert_eq!(review.len(), 1);
        assert_eq!(
            (review[0].kind, review[0].text.as_str()),
            (ReviewKind::Lesson, "Every empty state offers the next step.")
        );
        assert_eq!(review[0].asker, "T-61 Settings sheet");
        assert_eq!(review[0].consult, "s1/t1");
        assert_eq!(review[0].at, 1_000.0);
        let log = read_log(dir);
        let logged = &log.consults["s1/t1"];
        assert_eq!(logged.question, "Empty state:");
        assert_eq!(logged.source.as_deref(), Some("brain.md"));
        assert!(logged.settled);

        // A follow-up in the same block: only what's new.
        let two = answered(
            "t1",
            1_000.0,
            vec![
                round("Empty state:\na button or text?", FIRST),
                round("It's 280 wide", SECOND),
            ],
        );
        assert!(record(dir, "s1", "T-61 Settings sheet", &two).unwrap());
        let texts: Vec<String> = read_review(dir).into_iter().map(|l| l.text).collect();
        assert_eq!(
            texts,
            [
                "Every empty state offers the next step.",
                "Narrow sheets take links, not buttons."
            ]
        );
        let log = read_log(dir);
        assert_eq!(log.consults.len(), 1, "still one consultation");
        assert_eq!(log.consults["s1/t1"].assumptions, 1);

        // Not settled: logged, nothing to review.
        let open = answered(
            "t2",
            2_000.0,
            vec![round(
                "Which grey?",
                "Ask the owner.\n\n<consultation>\nsettled: no\nassumption: Grey 500.\n</consultation>",
            )],
        );
        assert!(record(dir, "s2", "Docs search", &open).unwrap());
        assert_eq!(read_review(dir).len(), 2);
        assert!(!read_log(dir).consults["s2/t2"].settled);
    }

    #[test]
    fn cons_086_088_accept_correct_and_skip_change_lessons_as_said() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        std::fs::write(dir.join(LESSONS_FILE), "- 2026-11-14: Colour only for meaning.").unwrap();
        let two = answered("t1", 1_000.0, vec![round("Q", FIRST), round("More", SECOND)]);
        record(dir, "s1", "Settings sheet", &two).unwrap();
        let extra = answered(
            "t9",
            3_000.0,
            vec![round(
                "Q2",
                "Fine.\n\n<consultation>\nsettled: yes\nassumption: Captions at 11px.\n</consultation>",
            )],
        );
        record(dir, "s1", "Settings sheet", &extra).unwrap();
        let lines = read_review(dir);
        assert_eq!(lines.len(), 3);
        let now = Local
            .with_ymd_and_hms(2026, 12, 2, 10, 0, 0)
            .unwrap()
            .timestamp_millis() as f64;

        // Accept: the line as it is.
        let done = settle(dir, &lines[0].id, &Review::Accept, now).unwrap();
        assert_eq!(done.wrote.as_deref(), Some("Every empty state offers the next step."));
        assert_eq!(
            std::fs::read_to_string(dir.join(LESSONS_FILE)).unwrap(),
            "- 2026-11-14: Colour only for meaning.\n- 2026-12-02: Every empty state offers the next step.\n"
        );
        // Correct: the owner's line instead, as one line.
        let correct = Review::Correct {
            text: " Narrow sheets take a link\nin the sentence. ".into(),
            ticket: false,
        };
        let done = settle(dir, &lines[1].id, &correct, now).unwrap();
        assert_eq!(
            done.wrote.as_deref(),
            Some("Narrow sheets take a link in the sentence.")
        );
        assert!(
            std::fs::read_to_string(dir.join(LESSONS_FILE))
                .unwrap()
                .ends_with("- 2026-12-02: Every empty state offers the next step.\n- 2026-12-02: Narrow sheets take a link in the sentence.\n")
        );
        // Skip: nothing written.
        let before = std::fs::read_to_string(dir.join(LESSONS_FILE)).unwrap();
        let done = settle(dir, &lines[2].id, &Review::Skip, now).unwrap();
        assert_eq!(done.wrote, None);
        assert_eq!(std::fs::read_to_string(dir.join(LESSONS_FILE)).unwrap(), before);
        assert!(read_review(dir).is_empty());

        // A line reviewed already, and an empty correction.
        assert_eq!(
            settle(dir, &lines[0].id, &Review::Skip, now).unwrap_err(),
            ConsultantError::Reviewed
        );
        record(
            dir,
            "s3",
            "Panel",
            &answered(
                "t3",
                4_000.0,
                vec![round(
                    "Q3",
                    "X.\n\n<consultation>\nsettled: yes\nlesson: Y.\n</consultation>",
                )],
            ),
        )
        .unwrap();
        let id = read_review(dir)[0].id.clone();
        let blank = Review::Correct {
            text: "  ".into(),
            ticket: false,
        };
        assert_eq!(
            settle(dir, &id, &blank, now).unwrap_err(),
            ConsultantError::NoCorrection
        );
        assert_eq!(read_review(dir).len(), 1, "still to review");

        // CONS-090: the week's numbers.
        let log = read_log(dir);
        assert_eq!(
            week(&log, 5_000.0),
            ConsultWeek {
                consultations: 3,
                from_written: 1,
                assumptions: 2,
                lessons: 0,
            },
            "reviewed on the 2nd of December 2026, after that week"
        );
        assert_eq!(week(&log, now).lessons, 2);
        assert_eq!(week(&log, now).consultations, 0, "asked long before");
        // CONS-091: newest first.
        let keys: Vec<String> = recent(&log).into_iter().map(|c| c.key).collect();
        assert_eq!(keys, ["s3/t3", "s1/t9", "s1/t1"]);
    }

    #[test]
    fn cons_080_sources_are_named_by_their_files() {
        assert_eq!(source_name("brain.md › Empty states").as_deref(), Some("brain.md"));
        assert_eq!(source_name("lessons.md 2026-11-14").as_deref(), Some("lessons.md"));
        assert_eq!(
            source_name("docs/specs/15-motion.md MOTION-036").as_deref(),
            Some("15-motion.md")
        );
        assert_eq!(source_name("brain, Colour").as_deref(), Some("brain.md"));
        assert_eq!(source_name("T-41").as_deref(), Some("T-41"));
        assert_eq!(
            main_source(["A (brain.md).\n\nB (lessons.md 2026-11-14).\n\nC (brain.md › Colour)."]).as_deref(),
            Some("brain.md")
        );
        assert_eq!(main_source(["Nothing cited."]), None);
    }

    #[test]
    fn cons_087_the_fix_ticket_says_what_was_wrong() {
        let line = ReviewLine {
            id: "l1".into(),
            kind: ReviewKind::Assumption,
            text: "Captions at 11px are fine.".into(),
            consult: "s/t".into(),
            session: "s".into(),
            asker: "T-61 Settings sheet".into(),
            at: 1.0,
        };
        let ticket = fix_ticket("ux", &line, "Captions are 12px; 11px only for times.");
        assert_eq!(
            ticket.title.as_deref(),
            Some("Follow UX's correction in T-61 Settings sheet")
        );
        assert!(
            ticket
                .brief
                .contains("which guessed, with nothing written to go on:\n“Captions at 11px are fine.”")
        );
        assert!(
            ticket
                .brief
                .contains("Its owner corrected it to:\n“Captions are 12px; 11px only for times.”")
        );
        assert_eq!(ticket.done_when.len(), 1);
    }
}
