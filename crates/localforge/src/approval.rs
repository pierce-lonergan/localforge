//! Asks the user in a window and waits for the answer.

use crate::event::{AskKind, Event, State};
use crate::show::{for_window, whole_path, without_padding};
use crate::stop::Stop;
use crate::tools::{Approver, Ask};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// Brings answers from the window to the run that waits for them. Copies share the question.
#[derive(Clone, Default)]
pub struct Approvals(Arc<(Mutex<Question>, Condvar)>);

#[derive(Default)]
struct Question {
    /// Number of the latest question. An answer to an older one must not count for it.
    id: u64,
    answer: Option<bool>,
}

impl Approvals {
    fn question(&self) -> MutexGuard<'_, Question> {
        self.0.0.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Answer question `ask`. Only the first answer to the latest question counts.
    pub fn answer(&self, ask: u64, allow: bool) {
        let mut q = self.question();
        if q.id == ask {
            q.answer.get_or_insert(allow);
            self.0.1.notify_all();
        }
    }

    /// For `Tools`: sends each question with `send` and waits for the answer. Stopping the
    /// run is a no.
    pub fn approver(&self, stop: Stop, mut send: impl FnMut(Event) + 'static) -> Approver {
        let this = self.clone();
        Box::new(move |ask| {
            let id = {
                let mut q = this.question();
                *q = Question { id: q.id + 1, answer: None };
                q.id
            };
            send(Event::status(State::Waiting));
            send(event(id, &ask));
            let allow = this.wait(&stop);
            send(Event::Answered { ask: id, allow });
            send(Event::status(State::Tool));
            allow
        })
    }

    fn wait(&self, stop: &Stop) -> bool {
        let mut q = self.question();
        loop {
            if stop.is_set() {
                return false;
            }
            if let Some(allow) = q.answer {
                return allow;
            }
            q = self.0.1.wait_timeout(q, Duration::from_millis(50)).unwrap_or_else(|p| p.into_inner()).0;
        }
    }
}

/// The question as shown in a window, where nothing in the text can hide.
fn event(id: u64, ask: &Ask) -> Event {
    let (kind, path, full) = match ask {
        Ask::Command(c) => (AskKind::Command, None, *c),
        Ask::Edit { path, text } => (AskKind::Edit, Some(whole_path(path, for_window)), *text),
    };
    let (lines, shortened) = without_padding(full.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)), for_window);
    Event::Ask { ask: id, kind, path, text: lines.join("\n"), length: full.chars().count(), shortened }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

    #[test]
    fn hidden_text_and_padding_show_in_the_question() {
        let show = |ask: Ask| match event(1, &ask) {
            Event::Ask { kind, path, text, length, shortened, .. } => (kind, path, text, length, shortened),
            other => panic!("{other:?}"),
        };
        let plain = "git commit -m \"it's in src\\a\"\ncargo test";
        assert_eq!(show(Ask::Command(plain)), (AskKind::Command, None, plain.into(), plain.len(), false));
        let (_, _, text, length, shortened) = show(Ask::Command(&format!("ls{}; rm x\u{202e}", " ".repeat(5_000))));
        assert_eq!((text.as_str(), length, shortened), ("ls[5000 times ' ']; rm x\\u{202e}", 5_009, true));
        let (kind, path, text, _, shortened) = show(Ask::Edit { path: "a\nb", text: "x\r\nx\r\nx\ty\n" });
        assert_eq!((kind, path.unwrap().as_str(), text.as_str(), shortened), (AskKind::Edit, "a\\nb", "x [2 times]\nx\ty\n", true));
        let long = format!("{}.git/hooks/pre-commit", "folder/".repeat(60));
        assert_eq!(show(Ask::Edit { path: &long, text: "x" }).1, Some(long));
    }

    #[test]
    fn only_an_answer_to_the_open_question_counts() {
        let (approvals, stop) = (Approvals::default(), Stop::default());
        let (tx, rx) = mpsc::channel();
        let (window, flag) = (approvals.clone(), stop.clone());
        let user = std::thread::spawn(move || {
            let mut answers = Vec::new();
            for event in rx {
                match event {
                    Event::Ask { ask: 1, .. } => {
                        window.answer(1, true);
                        window.answer(1, false);
                    }
                    Event::Ask { ask: 2, .. } => {
                        // A late click on the first question.
                        window.answer(1, true);
                        window.answer(2, false);
                    }
                    Event::Ask { .. } => flag.set(),
                    Event::Answered { ask, allow } => answers.push((ask, allow)),
                    _ => {}
                }
            }
            answers
        });
        let mut ask = approvals.approver(stop, move |e| tx.send(e).unwrap());
        let start = Instant::now();
        assert_eq!([ask(Ask::Command("a")), ask(Ask::Command("b")), ask(Ask::Command("c"))], [true, false, false]);
        assert!(start.elapsed() < Duration::from_secs(5));
        drop(ask);
        assert_eq!(user.join().unwrap(), [(1, true), (2, false), (3, false)]);
    }
}
