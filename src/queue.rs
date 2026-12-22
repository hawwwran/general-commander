//! Jobs that go on behind the window, one after another, and the list of them the
//! queue's own window shows: copies, moves and deletions.
//!
//! A copy or a move is measured before it starts, so that its bar can show a part of
//! the whole. A job that stops, because it failed or the user stopped it, stays in the
//! list with what stopped it, and the next one starts.

use std::sync::Arc;

use iced::alignment::Vertical;
use iced::widget::{button, column, container, progress_bar, row, scrollable, space, text};
use iced::{Element, Length, Task};

use crate::fs;
use crate::ops::{self, CANCELLED, Job, Tracker};
use crate::pane;
use crate::theme;
use crate::ui::{here, plain};

#[derive(Debug, Clone)]
pub enum Message {
    /// The copy with that id is through, or stopped.
    Ended(u64, Result<(), String>),
    Cancel(u64),
    /// Runs the copy that stopped once more, going on from where it stopped.
    Retry(u64),
    /// Takes the copies that are over out of the list.
    Clear,
}

pub enum Action {
    None,
    Run(Task<Message>),
    /// A copy ended, so folders on the screen may hold more than they show. With it
    /// comes the start of the next copy.
    Ended {
        next: Task<Message>,
        /// It did not get through, which the user should see.
        stopped: bool,
    },
}

enum Stage {
    Waiting,
    Running,
    Done,
    /// With what stopped it.
    Stopped(String),
}

struct Queued {
    id: u64,
    /// What the job is done to, in a few words: `"notes.txt"`, `3 items`.
    what: String,
    /// The folder it is taken from and, unless it is deleted, the one it goes to.
    places: String,
    tracker: Arc<Tracker>,
    stage: Stage,
    job: Job,
}

#[derive(Default)]
pub struct Queue {
    jobs: Vec<Queued>,
    ids: u64,
}

impl Queue {
    /// Puts the job at the end of the queue; it starts at once when nothing runs.
    pub fn add(&mut self, what: String, job: Job) -> Task<Message> {
        self.ids += 1;
        let places = match &job {
            Job::Copy(transfer) | Job::Move(transfer) => {
                format!("{}  to  {}", transfer.from.title(), transfer.to.title())
            }
            Job::Delete { from, .. } => from.title(),
        };
        self.jobs.push(Queued {
            id: self.ids,
            what,
            places,
            tracker: Arc::new(Tracker::default()),
            stage: Stage::Waiting,
            job,
        });
        self.start_next()
    }

    /// A copy is running, so the list changes without a message saying so.
    pub fn is_busy(&self) -> bool {
        self.jobs
            .iter()
            .any(|job| matches!(job.stage, Stage::Running))
    }

    /// A copy in the list stopped without the user stopping it.
    pub fn has_failed(&self) -> bool {
        self.jobs
            .iter()
            .any(|job| matches!(&job.stage, Stage::Stopped(why) if why != CANCELLED))
    }

    /// Stops the copy that runs and all that wait.
    pub fn cancel_all(&mut self) {
        for job in &mut self.jobs {
            job.cancel();
        }
    }

    pub fn update(&mut self, message: Message) -> Action {
        match message {
            Message::Ended(id, ended) => {
                let stopped = ended.is_err();
                if let Some(job) = self.jobs.iter_mut().find(|job| job.id == id) {
                    job.stage = match ended {
                        Ok(()) => Stage::Done,
                        Err(why) => Stage::Stopped(why),
                    };
                }
                Action::Ended {
                    next: self.start_next(),
                    stopped,
                }
            }
            Message::Cancel(id) => {
                if let Some(job) = self.jobs.iter_mut().find(|job| job.id == id) {
                    job.cancel();
                }
                Action::None
            }
            Message::Retry(id) => {
                let stopped =
                    |job: &&mut Queued| job.id == id && matches!(job.stage, Stage::Stopped(_));
                if let Some(job) = self.jobs.iter_mut().find(stopped) {
                    job.job = job.job.clone().resumed();
                    job.tracker = Arc::new(Tracker::default());
                    job.stage = Stage::Waiting;
                }
                Action::Run(self.start_next())
            }
            Message::Clear => {
                self.jobs.retain(|job| !job.is_over());
                Action::None
            }
        }
    }

    fn start_next(&mut self) -> Task<Message> {
        if self.is_busy() {
            return Task::none();
        }
        let waiting = |job: &&mut Queued| matches!(job.stage, Stage::Waiting);
        let Some(next) = self.jobs.iter_mut().find(waiting) else {
            return Task::none();
        };
        let job = next.job.clone();
        next.stage = Stage::Running;
        let (id, tracker) = (next.id, Arc::clone(&next.tracker));
        let work = move || {
            // A folder that cannot be read stops the job itself, with a better word
            // on it than the measuring has; until then the bar stays empty.
            let _ = ops::measure(&job, &tracker);
            ops::run(&job, &tracker)
        };
        Task::perform(fs::off_thread(work), move |ended| Message::Ended(id, ended))
    }
}

impl Queued {
    fn is_over(&self) -> bool {
        matches!(self.stage, Stage::Done | Stage::Stopped(_))
    }

    fn cancel(&mut self) {
        match self.stage {
            Stage::Waiting => self.stage = Stage::Stopped(CANCELLED.to_owned()),
            // It says so itself when it has stopped.
            Stage::Running => self.tracker.cancel(),
            Stage::Done | Stage::Stopped(_) => {}
        }
    }

    /// How far the copy is, from 0 to 1.
    fn part(&self, state: &ops::State) -> f32 {
        match self.stage {
            Stage::Waiting => 0.0,
            Stage::Done => 1.0,
            Stage::Running | Stage::Stopped(_) => match state.total {
                Some(total) if total > 0 => (state.bytes as f64 / total as f64).min(1.0) as f32,
                _ => 0.0,
            },
        }
    }
}

#[cfg_attr(feature = "tasket", tasket_probe_macros::locate)]
impl Queue {
    pub fn view(&self) -> Element<'_, Message> {
        let over = self.jobs.iter().filter(|job| job.is_over()).count();
        let count = if self.jobs.is_empty() {
            "Nothing is queued".to_owned()
        } else {
            format!("{over} of {} finished", self.jobs.len())
        };
        let mut head = row![text(count).size(13), space::horizontal()]
            .align_y(Vertical::Center)
            .height(28);
        if over > 0 {
            head = head.push(here(
                button(text("Clear finished").size(13))
                    .padding([4.0, 10.0])
                    .style(theme::other_button)
                    .on_press(Message::Clear),
            ));
        }
        let jobs = column(self.jobs.iter().map(Queued::view)).spacing(8);
        container(column![head, scrollable(jobs).spacing(6).height(Length::Fill)].spacing(10))
            .padding(14)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(theme::window)
            .into()
    }
}

#[cfg_attr(feature = "tasket", tasket_probe_macros::locate)]
impl Queued {
    fn view(&self) -> Element<'_, Message> {
        let state = self.tracker.state();
        let part = self.part(&state);
        let status = match &self.stage {
            Stage::Waiting => "Waiting".to_owned(),
            Stage::Running if state.total.is_some() => format!("{:.0} %", part * 100.0),
            // What is deleted is not measured: there is no part of a whole to show.
            Stage::Running if matches!(self.job, Job::Delete { .. }) => "Running".to_owned(),
            Stage::Running => "Counting".to_owned(),
            Stage::Done => "Done".to_owned(),
            Stage::Stopped(_) => "Stopped".to_owned(),
        };
        let mut counted = format!("{}: {}", self.job.verb(), state.done);
        if !matches!(self.job, Job::Delete { .. }) {
            counted.push_str(&format!(", {} bytes", pane::grouped(state.bytes)));
        }
        if state.skipped > 0 {
            counted.push_str(&format!(", skipped: {}", state.skipped));
        }
        let detail = match &self.stage {
            Stage::Waiting => String::new(),
            Stage::Running => state.current,
            Stage::Done => counted,
            Stage::Stopped(why) => format!("{why}. {counted}"),
        };
        let stopped = matches!(self.stage, Stage::Stopped(_));
        let mut last = row![
            plain(detail)
                .size(12)
                .width(Length::Fill)
                .style(move |theme| theme::detail(theme, stopped))
        ]
        .spacing(10)
        .align_y(Vertical::Center)
        .height(24);
        let action = match self.stage {
            Stage::Waiting | Stage::Running => Some(("Cancel", Message::Cancel(self.id))),
            // A deletion that stopped would trip over what it deleted already; the
            // user deletes the rest anew.
            Stage::Stopped(_) if matches!(self.job, Job::Delete { .. }) => None,
            Stage::Stopped(_) => Some(("Retry", Message::Retry(self.id))),
            Stage::Done => None,
        };
        if let Some((label, message)) = action {
            last = last.push(here(
                button(text(label).size(12))
                    .padding([3.0, 10.0])
                    .style(theme::other_button)
                    .on_press(message),
            ));
        }
        container(
            column![
                row![
                    plain(format!("{} {}", self.job.name(), self.what)).width(Length::Fill),
                    text(status).size(13)
                ]
                .spacing(10),
                plain(self.places.as_str())
                    .size(12)
                    .style(|theme| theme::detail(theme, false)),
                progress_bar(0.0..=1.0, part)
                    .girth(6)
                    .style(theme::progress),
                last,
            ]
            .spacing(6),
        )
        .padding([10.0, 12.0])
        .width(Length::Fill)
        .style(theme::card)
        .into()
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;
    use crate::fs::{Entry, Location};
    use crate::ops::{Existing, Transfer};
    use crate::testdir::TestDir;

    fn copy_of(name: &str, from: &TestDir, to: &TestDir) -> Job {
        fs::write(from.path().join(name), "content").unwrap();
        let from = Location::local(from.path().to_owned());
        let entries: Vec<Entry> = from.backend.list(&from.dir).unwrap();
        Job::Copy(Transfer {
            entries: entries
                .into_iter()
                .filter(|entry| entry.name == name)
                .collect(),
            from,
            to: Location::local(to.path().to_owned()),
            existing: Existing::Skip,
            resume: false,
        })
    }

    fn stages(queue: &Queue) -> Vec<&'static str> {
        let stage = |job: &Queued| match job.stage {
            Stage::Waiting => "waiting",
            Stage::Running => "running",
            Stage::Done => "done",
            Stage::Stopped(_) => "stopped",
        };
        queue.jobs.iter().map(stage).collect()
    }

    #[test]
    fn one_copy_runs_at_a_time_in_the_order_they_came() {
        let (from, to) = (TestDir::new(), TestDir::new());
        let mut queue = Queue::default();
        let _ = queue.add("a".into(), copy_of("a", &from, &to));
        let _ = queue.add("b".into(), copy_of("b", &from, &to));
        let _ = queue.add("c".into(), copy_of("c", &from, &to));
        assert_eq!(stages(&queue), ["running", "waiting", "waiting"]);
        assert!(queue.is_busy());

        assert!(!queue.has_failed());
        let _ = queue.update(Message::Ended(1, Err("No room".into())));
        assert_eq!(stages(&queue), ["stopped", "running", "waiting"]);
        assert!(queue.has_failed());

        let _ = queue.update(Message::Ended(2, Ok(())));
        let _ = queue.update(Message::Ended(3, Ok(())));
        assert_eq!(stages(&queue), ["stopped", "done", "done"]);
        assert!(!queue.is_busy());

        let _ = queue.update(Message::Clear);
        assert!(queue.jobs.is_empty());
    }

    #[test]
    fn a_copy_that_stopped_can_be_run_again_from_where_it_stopped() {
        let (from, to) = (TestDir::new(), TestDir::new());
        let mut queue = Queue::default();
        let _ = queue.add("a".into(), copy_of("a", &from, &to));
        let _ = queue.add("b".into(), copy_of("b", &from, &to));
        let _ = queue.update(Message::Retry(1));
        assert_eq!(stages(&queue), ["running", "waiting"], "it has not stopped");

        let _ = queue.update(Message::Ended(1, Err("The line dropped".into())));
        assert_eq!(stages(&queue), ["stopped", "running"]);
        let before = Arc::clone(&queue.jobs[0].tracker);
        // It waits its turn behind the copy that runs.
        let _ = queue.update(Message::Retry(1));
        assert_eq!(stages(&queue), ["waiting", "running"]);
        assert!(matches!(&queue.jobs[0].job, Job::Copy(transfer) if transfer.resume));
        assert!(
            !Arc::ptr_eq(&before, &queue.jobs[0].tracker),
            "counted anew"
        );
        assert!(!queue.has_failed());

        let _ = queue.update(Message::Ended(2, Ok(())));
        assert_eq!(stages(&queue), ["running", "done"]);
    }

    #[test]
    fn a_copy_that_waits_is_stopped_at_once_and_never_runs() {
        let (from, to) = (TestDir::new(), TestDir::new());
        let mut queue = Queue::default();
        let _ = queue.add("a".into(), copy_of("a", &from, &to));
        let _ = queue.add("b".into(), copy_of("b", &from, &to));
        let _ = queue.add("c".into(), copy_of("c", &from, &to));

        let _ = queue.update(Message::Cancel(2));
        assert_eq!(stages(&queue), ["running", "stopped", "waiting"]);
        // The one that runs stops when its thread sees the word.
        let _ = queue.update(Message::Cancel(1));
        assert_eq!(stages(&queue), ["running", "stopped", "waiting"]);

        let _ = queue.update(Message::Ended(1, Err(CANCELLED.into())));
        assert_eq!(stages(&queue), ["stopped", "stopped", "running"]);

        assert!(!queue.has_failed(), "stopped by the user is not failed");

        queue.cancel_all();
        let _ = queue.update(Message::Clear);
        assert_eq!(stages(&queue), ["running"], "it has not said it stopped");
    }

    #[test]
    fn a_deletion_is_listed_by_its_own_name_and_folder() {
        let (from, to) = (TestDir::new(), TestDir::new());
        let Job::Copy(transfer) = copy_of("a", &from, &to) else {
            unreachable!()
        };
        let delete = Job::Delete {
            from: transfer.from.clone(),
            entries: transfer.entries.clone(),
            trash: false,
        };
        let mut queue = Queue::default();
        let _ = queue.add("\"a\"".into(), delete);
        let _ = queue.add("\"a\"".into(), Job::Move(transfer));
        assert_eq!(queue.jobs[0].job.name(), "Delete");
        assert_eq!(queue.jobs[0].places, from.path().display().to_string());
        assert_eq!(queue.jobs[1].job.name(), "Move");
        assert!(queue.jobs[1].places.contains("  to  "));
    }

    #[test]
    fn the_bar_is_the_part_of_the_bytes_that_went_over() {
        let (from, to) = (TestDir::new(), TestDir::new());
        let mut queue = Queue::default();
        let _ = queue.add("a".into(), copy_of("a", &from, &to));
        let job = &mut queue.jobs[0];
        let state = |bytes, total| ops::State {
            bytes,
            total,
            ..ops::State::default()
        };
        assert_eq!(job.part(&state(50, None)), 0.0, "not measured yet");
        assert_eq!(job.part(&state(50, Some(200))), 0.25);
        assert_eq!(job.part(&state(0, Some(0))), 0.0, "only empty files");
        assert_eq!(
            job.part(&state(300, Some(200))),
            1.0,
            "a file grew meanwhile"
        );
        job.stage = Stage::Done;
        assert_eq!(job.part(&state(0, Some(200))), 1.0, "all was skipped");
    }
}
