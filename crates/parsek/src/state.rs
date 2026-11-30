//! The application's view of the service: the latest snapshot of every slice.
//!
//! [`AppState`] is deliberately dumb. The service sends complete snapshots, so
//! the reducer [`AppState::apply`] only replaces what it had; the few derived
//! values the views need (the model status chip, first-run progress) are pure
//! functions of the snapshots and are unit-tested here, without a window.

use std::collections::{BTreeMap, HashMap};

use parsek_core::{
    Blocker, Event, InstallState, JobId, JobStage, JobView, ModelId, ModelView, Notice,
    RuntimeState, Settings, TableView, WorkbookState,
};

/// Latest snapshots reported by the service, plus notices not yet shown.
#[derive(Debug)]
pub(crate) struct AppState {
    /// The user's preferences.
    pub(crate) settings: Settings,
    /// Every known model, in service order.
    pub(crate) models: Vec<ModelView>,
    /// State of the inference runtime.
    pub(crate) runtime: RuntimeState,
    /// The workbook slot.
    pub(crate) workbook: WorkbookState,
    /// Jobs keyed by arrival order, so the list order never changes under the user.
    jobs: BTreeMap<u64, JobView>,
    /// Arrival key of each job.
    arrival: HashMap<JobId, u64>,
    /// Next arrival key.
    next_arrival: u64,
    /// Notices received but not yet presented.
    notices: Vec<Notice>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            settings: Settings::default(),
            models: Vec::new(),
            runtime: RuntimeState::Idle,
            workbook: WorkbookState::None,
            jobs: BTreeMap::new(),
            arrival: HashMap::new(),
            next_arrival: 0,
            notices: Vec::new(),
        }
    }
}

/// What the model card shows about the selected model.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ModelStatus {
    /// No model has been chosen.
    NoneChosen,
    /// The chosen model's file is not on disk.
    NotInstalled,
    /// The chosen model is downloading; whole percent complete.
    Downloading(u8),
    /// The download finished and is being verified.
    Verifying,
    /// The model is being loaded into memory.
    Loading,
    /// On disk (and loaded, or loadable on demand).
    Ready,
    /// Downloading or loading failed; the message is user-presentable.
    Failed(String),
}

/// Why documents waiting for the model are still waiting, and what moves
/// them forward. Derived from the selected model and the runtime, so every
/// waiting job row tells the same story as the model card.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum ModelWait {
    /// No model is selected: the user has to choose one.
    NoneChosen,
    /// The selected model is downloading.
    Downloading {
        /// Display name of the model.
        name: String,
        /// Bytes on disk so far.
        received_bytes: u64,
        /// Size of the complete file.
        total_bytes: u64,
        /// Smoothed transfer rate.
        bytes_per_second: u64,
    },
    /// The download finished and is being verified.
    Verifying,
    /// The installed model is being loaded into memory.
    Loading,
    /// The selected model is not on disk and no download is running (the user
    /// cancelled it): only the user can start it again.
    DownloadStopped {
        /// The model to download.
        id: ModelId,
        /// Bytes already on disk; non-zero means the download resumes.
        partial_bytes: u64,
    },
    /// The last download attempt failed.
    DownloadFailed {
        /// The model to download again.
        id: ModelId,
        /// User-presentable reason.
        message: String,
    },
    /// The installed model could not be loaded; another model is needed.
    LoadFailed(String),
    /// The model is installed and loadable: the job starts on its own.
    Starting,
}

/// The one-click fix a waiting job row offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum WaitAction {
    /// Open the models dialog.
    ChooseModel,
    /// Start the selected model's download from the beginning.
    Download(ModelId),
    /// Continue an interrupted download.
    Resume(ModelId),
    /// Download again after a failure.
    RetryDownload(ModelId),
}

impl ModelWait {
    /// The fix to offer, if the wait does not end on its own.
    pub(crate) fn action(&self) -> Option<WaitAction> {
        match self {
            Self::NoneChosen | Self::LoadFailed(_) => Some(WaitAction::ChooseModel),
            Self::DownloadStopped { id, partial_bytes: 0 } => {
                Some(WaitAction::Download(id.clone()))
            }
            Self::DownloadStopped { id, .. } => Some(WaitAction::Resume(id.clone())),
            Self::DownloadFailed { id, .. } => Some(WaitAction::RetryDownload(id.clone())),
            Self::Downloading { .. } | Self::Verifying | Self::Loading | Self::Starting => None,
        }
    }
}

/// What a queued job row shows about the prerequisite it waits for.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum JobWait {
    /// No usable workbook is open.
    Workbook,
    /// The model is not ready yet.
    Model {
        /// Why, and what moves it forward.
        wait: ModelWait,
        /// `true` for the first job waiting for the model: only that row shows
        /// the details (progress, message, action), so a long queue stays calm.
        lead: bool,
    },
}

impl AppState {
    /// Applies one service event.
    pub(crate) fn apply(&mut self, event: Event) {
        match event {
            Event::Settings(settings) => self.settings = settings,
            Event::Models(models) => self.models = models,
            Event::Runtime(runtime) => self.runtime = runtime,
            Event::Workbook(workbook) => self.workbook = workbook,
            Event::Job(job) => {
                if let Some(key) = self.arrival.get(&job.id) {
                    self.jobs.insert(*key, job);
                } else {
                    let key = self.next_arrival;
                    self.next_arrival += 1;
                    self.arrival.insert(job.id, key);
                    self.jobs.insert(key, job);
                }
            }
            Event::JobRemoved(id) => {
                if let Some(key) = self.arrival.remove(&id) {
                    self.jobs.remove(&key);
                }
            }
            Event::Notice(notice) => self.notices.push(notice),
        }
    }

    /// Jobs in the order they were first reported.
    pub(crate) fn jobs(&self) -> impl DoubleEndedIterator<Item = &JobView> + ExactSizeIterator {
        self.jobs.values()
    }

    /// The job with this identifier, if it is still listed.
    pub(crate) fn job(&self, id: JobId) -> Option<&JobView> {
        self.arrival.get(&id).and_then(|key| self.jobs.get(key))
    }

    /// `true` when at least one job is in a terminal stage.
    pub(crate) fn has_finished_jobs(&self) -> bool {
        self.jobs.values().any(|job| job.stage.is_terminal())
    }

    /// Removes and returns the notices received since the last call.
    pub(crate) fn take_notices(&mut self) -> Vec<Notice> {
        std::mem::take(&mut self.notices)
    }

    /// The model selected for extraction.
    pub(crate) fn selected_model(&self) -> Option<&ModelView> {
        self.models.iter().find(|model| model.selected)
    }

    /// The detected table of the open workbook, when it is usable.
    pub(crate) fn table(&self) -> Option<&TableView> {
        match &self.workbook {
            WorkbookState::Open(view) => view.target.as_ref().ok(),
            WorkbookState::None | WorkbookState::Unavailable { .. } => None,
        }
    }

    /// What to show about the selected model.
    pub(crate) fn model_status(&self) -> ModelStatus {
        let Some(model) = self.selected_model() else {
            return ModelStatus::NoneChosen;
        };
        match &model.install {
            InstallState::NotInstalled { .. } => ModelStatus::NotInstalled,
            InstallState::Downloading { received_bytes, total_bytes, .. } => {
                ModelStatus::Downloading(crate::format::percent(*received_bytes, *total_bytes))
            }
            InstallState::Verifying => ModelStatus::Verifying,
            InstallState::Failed(message) => ModelStatus::Failed(message.clone()),
            InstallState::Installed => match &self.runtime {
                RuntimeState::Loading => ModelStatus::Loading,
                RuntimeState::Failed(message) => ModelStatus::Failed(message.clone()),
                RuntimeState::Idle | RuntimeState::Ready => ModelStatus::Ready,
            },
        }
    }

    /// Why jobs waiting for the model are waiting.
    pub(crate) fn model_wait(&self) -> ModelWait {
        let Some(model) = self.selected_model() else {
            return ModelWait::NoneChosen;
        };
        match &model.install {
            InstallState::NotInstalled { partial_bytes } => {
                ModelWait::DownloadStopped { id: model.id.clone(), partial_bytes: *partial_bytes }
            }
            InstallState::Downloading { received_bytes, total_bytes, bytes_per_second } => {
                ModelWait::Downloading {
                    name: model.name.clone(),
                    received_bytes: *received_bytes,
                    total_bytes: *total_bytes,
                    bytes_per_second: *bytes_per_second,
                }
            }
            InstallState::Verifying => ModelWait::Verifying,
            InstallState::Failed(message) => {
                ModelWait::DownloadFailed { id: model.id.clone(), message: message.clone() }
            }
            InstallState::Installed => match &self.runtime {
                RuntimeState::Loading => ModelWait::Loading,
                RuntimeState::Failed(message) => ModelWait::LoadFailed(message.clone()),
                RuntimeState::Idle | RuntimeState::Ready => ModelWait::Starting,
            },
        }
    }

    /// The first listed job that is queued behind the model, if any.
    pub(crate) fn first_model_waiter(&self) -> Option<JobId> {
        self.jobs
            .values()
            .find(|job| job.stage == JobStage::Queued && job.waiting_for == Some(Blocker::Model))
            .map(|job| job.id)
    }

    /// What `job`'s row shows about its prerequisite, given the first model
    /// waiter (from [`AppState::first_model_waiter`], computed once per frame).
    pub(crate) fn job_wait(&self, job: &JobView, lead: Option<JobId>) -> Option<JobWait> {
        if job.stage != JobStage::Queued {
            return None;
        }
        match job.waiting_for? {
            Blocker::Workbook => Some(JobWait::Workbook),
            Blocker::Model => {
                Some(JobWait::Model { wait: self.model_wait(), lead: lead == Some(job.id) })
            }
        }
    }

    /// First-run step 1: a model is chosen and installed.
    pub(crate) fn model_step_done(&self) -> bool {
        matches!(self.model_status(), ModelStatus::Ready | ModelStatus::Loading)
    }

    /// First-run step 2: a usable workbook is open.
    pub(crate) fn workbook_step_done(&self) -> bool {
        self.table().is_some()
    }

    /// Progress of first-run step 1.
    pub(crate) fn model_step(&self) -> StepProgress {
        StepProgress::of(self.selected_model().is_some(), self.model_step_done())
    }

    /// Progress of first-run step 2.
    pub(crate) fn workbook_step(&self) -> StepProgress {
        let chosen = !matches!(self.workbook, WorkbookState::None);
        StepProgress::of(chosen, self.workbook_step_done())
    }
}

/// How far the user got with one first-run step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StepProgress {
    /// Nothing chosen yet: the card's title is the step's instruction.
    Todo,
    /// Chosen but not usable yet (downloading, empty sheet, …): the card
    /// shows its plain title, since repeating the instruction would suggest
    /// the choice was lost, and explains the rest in its body.
    Started,
    /// Usable.
    Done,
}

impl StepProgress {
    fn of(chosen: bool, done: bool) -> Self {
        match (chosen, done) {
            (_, true) => Self::Done,
            (true, false) => Self::Started,
            (false, false) => Self::Todo,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use parsek_core::{
        AppendSummary, JobStage, MemoryFit, ModelId, NoticeLevel, TargetProblem, ThemeMode,
        WorkbookView,
    };

    use super::*;

    fn model(id: &str, selected: bool, install: InstallState) -> ModelView {
        ModelView {
            id: ModelId::new(id),
            name: id.to_owned(),
            description: String::new(),
            parameters: "4B".to_owned(),
            quantization: "Q4_K_M".to_owned(),
            size_bytes: 100,
            license: "Apache-2.0".to_owned(),
            homepage: String::new(),
            custom: false,
            recommended: false,
            fit: MemoryFit::Comfortable,
            install,
            selected,
        }
    }

    fn job(id: u64, stage: JobStage) -> JobView {
        JobView {
            id: JobId(id),
            source: PathBuf::from(format!("{id}.pdf")),
            stage,
            waiting_for: None,
            pages: None,
            columns: Vec::new(),
            rows: Vec::new(),
            warnings: Vec::new(),
            issues: Vec::new(),
            duplicate_of: None,
        }
    }

    fn ids(state: &AppState) -> Vec<u64> {
        state.jobs().map(|job| job.id.0).collect()
    }

    #[test]
    fn starts_empty() {
        let state = AppState::default();
        assert_eq!(state.model_status(), ModelStatus::NoneChosen);
        assert_eq!(state.jobs().len(), 0);
        assert!(!state.model_step_done());
        assert!(!state.workbook_step_done());
        assert!(!state.has_finished_jobs());
    }

    #[test]
    fn snapshots_replace_previous_values() {
        let mut state = AppState::default();
        let settings =
            Settings { auto_append: true, theme: ThemeMode::Dark, ..Settings::default() };
        state.apply(Event::Settings(settings.clone()));
        assert_eq!(state.settings, settings);
        state.apply(Event::Runtime(RuntimeState::Loading));
        assert_eq!(state.runtime, RuntimeState::Loading);
        state.apply(Event::Models(vec![model("a", false, InstallState::Installed)]));
        state.apply(Event::Models(vec![model("b", false, InstallState::Installed)]));
        assert_eq!(state.models.len(), 1);
        assert_eq!(state.models[0].id.as_str(), "b");
    }

    #[test]
    fn jobs_keep_arrival_order_across_updates_and_removals() {
        let mut state = AppState::default();
        // Identifiers deliberately not in numeric order.
        state.apply(Event::Job(job(7, JobStage::Queued)));
        state.apply(Event::Job(job(3, JobStage::Queued)));
        state.apply(Event::Job(job(9, JobStage::Queued)));
        assert_eq!(ids(&state), [7, 3, 9]);

        state.apply(Event::Job(job(3, JobStage::Reading)));
        assert_eq!(ids(&state), [7, 3, 9]);
        assert_eq!(state.job(JobId(3)).map(|job| &job.stage), Some(&JobStage::Reading));

        state.apply(Event::JobRemoved(JobId(7)));
        assert_eq!(ids(&state), [3, 9]);
        assert!(state.job(JobId(7)).is_none());

        // Removing an unknown job is harmless; a re-added job goes to the end.
        state.apply(Event::JobRemoved(JobId(42)));
        state.apply(Event::Job(job(7, JobStage::Queued)));
        assert_eq!(ids(&state), [3, 9, 7]);
    }

    #[test]
    fn finished_and_review_counts() {
        let mut state = AppState::default();
        state.apply(Event::Job(job(1, JobStage::Review)));
        state.apply(Event::Job(job(2, JobStage::Extracting { progress: 0.5 })));
        assert!(!state.has_finished_jobs());
        state.apply(Event::Job(job(
            2,
            JobStage::Done(AppendSummary {
                workbook: PathBuf::from("w.xlsx"),
                sheet: "Sheet1".to_owned(),
                first_row: 2,
                rows: 1,
            }),
        )));
        assert!(state.has_finished_jobs());
    }

    #[test]
    fn notices_are_taken_once() {
        let mut state = AppState::default();
        let notice = Notice { level: NoticeLevel::Warning, message: "x".to_owned() };
        state.apply(Event::Notice(notice.clone()));
        assert_eq!(state.take_notices(), [notice]);
        assert!(state.take_notices().is_empty());
    }

    #[test]
    fn model_status_follows_install_and_runtime() {
        let mut state = AppState::default();
        state.apply(Event::Models(vec![model("a", false, InstallState::Installed)]));
        assert_eq!(state.model_status(), ModelStatus::NoneChosen);

        let cases = [
            (InstallState::NotInstalled { partial_bytes: 5 }, ModelStatus::NotInstalled),
            (
                InstallState::Downloading {
                    received_bytes: 42,
                    total_bytes: 100,
                    bytes_per_second: 1,
                },
                ModelStatus::Downloading(42),
            ),
            (InstallState::Verifying, ModelStatus::Verifying),
            (InstallState::Failed("disk full".to_owned()), ModelStatus::Failed("disk full".into())),
            (InstallState::Installed, ModelStatus::Ready),
        ];
        for (install, expected) in cases {
            state.apply(Event::Models(vec![model("a", true, install)]));
            assert_eq!(state.model_status(), expected);
        }

        state.apply(Event::Runtime(RuntimeState::Loading));
        assert_eq!(state.model_status(), ModelStatus::Loading);
        assert!(state.model_step_done());
        state.apply(Event::Runtime(RuntimeState::Failed("bad file".to_owned())));
        assert_eq!(state.model_status(), ModelStatus::Failed("bad file".to_owned()));
        assert!(!state.model_step_done());
        state.apply(Event::Runtime(RuntimeState::Ready));
        assert!(state.model_step_done());
        assert_eq!(state.selected_model().map(|m| m.id.as_str()), Some("a"));
    }

    #[test]
    fn model_wait_follows_install_and_runtime() {
        let mut state = AppState::default();
        assert_eq!(state.model_wait(), ModelWait::NoneChosen);
        state.apply(Event::Models(vec![model("other", false, InstallState::Installed)]));
        assert_eq!(state.model_wait(), ModelWait::NoneChosen);

        let id = ModelId::new("a");
        let downloading =
            InstallState::Downloading { received_bytes: 42, total_bytes: 100, bytes_per_second: 7 };
        let cases = [
            (
                InstallState::NotInstalled { partial_bytes: 0 },
                RuntimeState::Idle,
                ModelWait::DownloadStopped { id: id.clone(), partial_bytes: 0 },
            ),
            (
                InstallState::NotInstalled { partial_bytes: 5 },
                RuntimeState::Idle,
                ModelWait::DownloadStopped { id: id.clone(), partial_bytes: 5 },
            ),
            (
                downloading,
                RuntimeState::Idle,
                ModelWait::Downloading {
                    name: "a".to_owned(),
                    received_bytes: 42,
                    total_bytes: 100,
                    bytes_per_second: 7,
                },
            ),
            (InstallState::Verifying, RuntimeState::Idle, ModelWait::Verifying),
            (
                InstallState::Failed("offline".to_owned()),
                RuntimeState::Idle,
                ModelWait::DownloadFailed { id: id.clone(), message: "offline".to_owned() },
            ),
            (InstallState::Installed, RuntimeState::Loading, ModelWait::Loading),
            (
                InstallState::Installed,
                RuntimeState::Failed("bad file".to_owned()),
                ModelWait::LoadFailed("bad file".to_owned()),
            ),
            (InstallState::Installed, RuntimeState::Idle, ModelWait::Starting),
            (InstallState::Installed, RuntimeState::Ready, ModelWait::Starting),
            // A stale runtime failure does not hide the download in progress.
            (InstallState::Verifying, RuntimeState::Failed("old".to_owned()), ModelWait::Verifying),
        ];
        for (install, runtime, expected) in cases {
            state.apply(Event::Models(vec![
                model("other", false, InstallState::Installed),
                model("a", true, install),
            ]));
            state.apply(Event::Runtime(runtime));
            assert_eq!(state.model_wait(), expected);
        }
    }

    #[test]
    fn model_wait_offers_a_fix_only_when_nothing_is_in_progress() {
        let id = ModelId::new("a");
        let cases = [
            (ModelWait::NoneChosen, Some(WaitAction::ChooseModel)),
            (ModelWait::LoadFailed("x".to_owned()), Some(WaitAction::ChooseModel)),
            (
                ModelWait::DownloadStopped { id: id.clone(), partial_bytes: 0 },
                Some(WaitAction::Download(id.clone())),
            ),
            (
                ModelWait::DownloadStopped { id: id.clone(), partial_bytes: 1 },
                Some(WaitAction::Resume(id.clone())),
            ),
            (
                ModelWait::DownloadFailed { id: id.clone(), message: "x".to_owned() },
                Some(WaitAction::RetryDownload(id.clone())),
            ),
            (
                ModelWait::Downloading {
                    name: "a".to_owned(),
                    received_bytes: 0,
                    total_bytes: 1,
                    bytes_per_second: 0,
                },
                None,
            ),
            (ModelWait::Verifying, None),
            (ModelWait::Loading, None),
            (ModelWait::Starting, None),
        ];
        for (wait, expected) in cases {
            assert_eq!(wait.action(), expected, "{wait:?}");
        }
    }

    #[test]
    fn only_the_first_model_waiter_leads() {
        let waiting =
            |id, blocker| JobView { waiting_for: Some(blocker), ..job(id, JobStage::Queued) };
        let mut state = AppState::default();
        state.apply(Event::Models(vec![model("a", true, InstallState::Verifying)]));
        state.apply(Event::Job(job(1, JobStage::Reading)));
        state.apply(Event::Job(waiting(2, Blocker::Workbook)));
        state.apply(Event::Job(waiting(5, Blocker::Model)));
        state.apply(Event::Job(waiting(4, Blocker::Model)));
        state.apply(Event::Job(job(6, JobStage::Queued)));

        let lead = state.first_model_waiter();
        assert_eq!(lead, Some(JobId(5)));
        let wait_of = |state: &AppState, id| {
            let job = state.job(JobId(id)).cloned();
            job.and_then(|job| state.job_wait(&job, lead))
        };
        assert_eq!(wait_of(&state, 1), None);
        assert_eq!(wait_of(&state, 2), Some(JobWait::Workbook));
        assert_eq!(
            wait_of(&state, 5),
            Some(JobWait::Model { wait: ModelWait::Verifying, lead: true })
        );
        assert_eq!(
            wait_of(&state, 4),
            Some(JobWait::Model { wait: ModelWait::Verifying, lead: false })
        );
        assert_eq!(wait_of(&state, 6), None);

        // A blocker reported on a job that is no longer queued is ignored.
        let running = JobView { waiting_for: Some(Blocker::Model), ..job(9, JobStage::Reading) };
        assert_eq!(state.job_wait(&running, lead), None);

        // When the lead starts, the next waiter takes over.
        state.apply(Event::Job(job(5, JobStage::Reading)));
        assert_eq!(state.first_model_waiter(), Some(JobId(4)));
        state.apply(Event::JobRemoved(JobId(4)));
        assert_eq!(state.first_model_waiter(), None);
    }

    #[test]
    fn steps_leave_the_instruction_once_something_is_chosen() {
        let mut state = AppState::default();
        assert_eq!(state.model_step(), StepProgress::Todo);
        assert_eq!(state.workbook_step(), StepProgress::Todo);

        state.apply(Event::Models(vec![model("a", false, InstallState::Installed)]));
        assert_eq!(state.model_step(), StepProgress::Todo);
        for install in [
            InstallState::NotInstalled { partial_bytes: 0 },
            InstallState::Downloading { received_bytes: 1, total_bytes: 2, bytes_per_second: 1 },
            InstallState::Verifying,
            InstallState::Failed("x".to_owned()),
        ] {
            state.apply(Event::Models(vec![model("a", true, install)]));
            assert_eq!(state.model_step(), StepProgress::Started);
        }
        state.apply(Event::Models(vec![model("a", true, InstallState::Installed)]));
        assert_eq!(state.model_step(), StepProgress::Done);

        state.apply(Event::Workbook(WorkbookState::Unavailable {
            path: PathBuf::from("w.xlsx"),
            message: "locked".to_owned(),
        }));
        assert_eq!(state.workbook_step(), StepProgress::Started);
        state.apply(Event::Workbook(WorkbookState::Open(WorkbookView {
            path: PathBuf::from("w.xlsx"),
            sheets: vec!["Sheet1".to_owned()],
            sheet: "Sheet1".to_owned(),
            target: Err(TargetProblem::EmptySheet),
        })));
        assert_eq!(state.workbook_step(), StepProgress::Started);
        state.apply(Event::Workbook(WorkbookState::Open(WorkbookView {
            path: PathBuf::from("w.xlsx"),
            sheets: vec!["Sheet1".to_owned()],
            sheet: "Sheet1".to_owned(),
            target: Ok(TableView { columns: Vec::new(), header_row: 1, records: 0, next_row: 2 }),
        })));
        assert_eq!(state.workbook_step(), StepProgress::Done);
    }

    #[test]
    fn workbook_step_needs_a_usable_table() {
        let mut state = AppState::default();
        let open = |target| {
            WorkbookState::Open(WorkbookView {
                path: PathBuf::from("w.xlsx"),
                sheets: vec!["Sheet1".to_owned()],
                sheet: "Sheet1".to_owned(),
                target,
            })
        };
        state.apply(Event::Workbook(open(Err(TargetProblem::EmptySheet))));
        assert!(!state.workbook_step_done());
        state.apply(Event::Workbook(WorkbookState::Unavailable {
            path: PathBuf::from("w.xlsx"),
            message: "locked".to_owned(),
        }));
        assert!(state.table().is_none());
        state.apply(Event::Workbook(open(Ok(TableView {
            columns: Vec::new(),
            header_row: 1,
            records: 0,
            next_row: 2,
        }))));
        assert!(state.workbook_step_done());
    }
}
