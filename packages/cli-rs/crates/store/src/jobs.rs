//! Running background jobs of the session trees a view synced (TS `data.job`). Settled jobs leave the store.

use std::collections::{HashMap, HashSet};

use indexmap::IndexMap;
use opencode_api::generated::*;

use crate::changes::Touched;
use crate::core::{Effect, Jobs, Ticket};
use crate::reads::{Read, SessionRead};
use crate::sessions::SessionKey;
use crate::state::{Error, Overlay, State};

impl State {
    /// Running jobs owned by `session` or any session below it: a synced tree's listed members, plus jobs whose
    /// owner loaded session info places below it. In arrival order.
    pub fn jobs(&self, session: &SessionID) -> Vec<&JobInfo> {
        let members = self.sessions.get(session).and_then(|session| session.job_tree.as_ref());
        self.jobs
            .values()
            .filter(|job| members.is_some_and(|members| members.contains(job.id())) || self.job_within(job, session))
            .collect()
    }

    /// The running jobs in each session's tree (TS `ownedJobs`), by session, each in the order of `jobs`. A subagent
    /// job belongs to the child it runs, which runs in a direct child of the session that started it, so a child whose
    /// parent is not loaded still reaches it. One walk up from each job serves a whole family, where asking per member
    /// walked every job once per member.
    pub fn owned_jobs<'a>(&'a self, jobs: &[&'a JobInfo]) -> HashMap<&'a str, Vec<&'a JobInfo>> {
        let mut owned: HashMap<&str, Vec<&JobInfo>> = HashMap::new();
        for job in jobs {
            let owner = job.session_id();
            let child = match job {
                JobInfo::Subagent(job) => Some(job.child_session_id.as_str()),
                _ => None,
            };
            let mut current = Some(child.unwrap_or(owner));
            while let Some(id) = current {
                let list = owned.entry(id).or_default();
                // Seen on this walk: the parents loop.
                if list.last().is_some_and(|last| std::ptr::eq(*last, *job)) {
                    break;
                }
                list.push(job);
                let parent = self.session(id).and_then(|info| info.parent_id.as_ref()).map(SessionID::as_str);
                current = parent.or_else(|| (Some(id) == child).then_some(owner));
            }
        }
        owned
    }

    pub(crate) fn on_job_updated(&mut self, info: &JobInfo) {
        if info.status() != Some(&JobStatus::Running) {
            return self.end_job(info.id());
        }
        for read in self.sessions.iter_mut().filter_map(|session| session.job_read.as_mut()) {
            read.record(info.id(), Some(info.clone()));
        }
        self.jobs.insert(info.id().to_owned(), info.clone());
        let roots: Vec<SessionKey> = self
            .sessions
            .iter()
            .filter(|session| session.job_tree.is_some() && self.job_within(info, &session.id))
            .filter_map(|session| self.sessions.key(&session.id))
            .collect();
        for root in roots {
            self.sessions[root].job_tree.get_or_insert_default().insert(info.id().to_owned());
        }
        self.log_job(info);
    }

    /// A subagent job runs one busy period of its child, so the child's execution ending ends the job too. A server
    /// without `experimental.job.updated` lists the job but never says it ended.
    pub(crate) fn end_subagent_jobs(&mut self, child: &SessionID) {
        let ended: Vec<String> = self
            .jobs
            .values()
            .filter(|job| matches!(job, JobInfo::Subagent(job) if job.child_session_id == *child))
            .map(|job| job.id().to_owned())
            .collect();
        for id in ended {
            self.end_job(&id);
        }
    }

    /// Drops a settled job, also from the list reads in flight.
    fn end_job(&mut self, id: &str) {
        for read in self.sessions.iter_mut().filter_map(|session| session.job_read.as_mut()) {
            read.record(id, None);
        }
        let Some(job) = self.jobs.shift_remove(id) else { return };
        for members in self.sessions.iter_mut().filter_map(|session| session.job_tree.as_mut()) {
            members.remove(id);
        }
        self.log_job(&job);
    }

    /// Forgets a tree's jobs (its session was removed).
    pub(crate) fn remove_job_tree(&mut self, root: SessionKey) {
        let session = &mut self.sessions[root];
        session.job_read = None;
        session.reads[SessionRead::Jobs].invalidate();
        let Some(members) = session.job_tree.take() else { return };
        for id in &members {
            if let Some(job) = self.jobs.shift_remove(id) {
                self.log_job(&job);
            }
        }
    }

    /// Logs a job's owner, and the child a subagent job runs.
    fn log_job(&mut self, job: &JobInfo) {
        self.touch(job.session_id(), Touched::JOBS);
        if let JobInfo::Subagent(job) = job {
            self.touch(&job.child_session_id, Touched::JOBS);
        }
    }

    /// Reads the synced trees again, after `server.connected`.
    pub(crate) fn job_roots(&mut self, effects: &mut Vec<Effect>) {
        for session in self.sessions.iter_mut().filter(|session| session.job_tree.is_some()) {
            session.reads[SessionRead::Jobs].invalidate();
            effects.push(Effect::Jobs(session.id.clone()));
        }
    }

    /// Whether a session is `ancestor` or below it, by the parents in loaded session info.
    fn within_tree(&self, session: &SessionID, ancestor: &SessionID) -> bool {
        let mut seen = HashSet::new();
        let mut current = Some(session);
        while let Some(id) = current {
            if id == ancestor {
                return true;
            }
            if !seen.insert(id) {
                return false;
            }
            current = self.session(id).and_then(|info| info.parent_id.as_ref());
        }
        false
    }

    /// A subagent job's session is the parent of the child it runs, so either places it in a tree.
    fn job_within(&self, job: &JobInfo, ancestor: &SessionID) -> bool {
        let owner = SessionID(job.session_id().to_owned());
        self.within_tree(&owner, ancestor)
            || matches!(job, JobInfo::Subagent(job) if self.within_tree(&job.child_session_id, ancestor))
    }

    /// Begins a read of the running jobs of the tree under the session of `ticket`. Job events received during the read
    /// apply over its answer.
    pub(crate) fn begin_jobs(&mut self, ticket: Ticket) -> Jobs {
        let read = self.token();
        let record = &mut self.sessions[ticket.session()];
        record.job_read = Some(Overlay::new(read));
        Jobs { ticket, root: record.id.clone(), read }
    }

    /// Publishes the job read `read` of `root`, with the events that overtook it. An overflowed overlay publishes
    /// nothing and reads again.
    pub(crate) fn complete_jobs(&mut self, jobs: Jobs, result: Result<Vec<JobInfo>, Error>, effects: &mut Vec<Effect>) {
        let root = jobs.root;
        let read = self
            .sessions
            .get_mut(&root)
            .and_then(|session| session.job_read.take_if(|read| read.ticket() == jobs.read));
        let list = match result {
            Ok(list) => list,
            Err(error) => return self.evict_missing(&error),
        };
        let Some(read) = read else { return };
        let Some(changes) = read.into_changes() else {
            self.invalidate(Read::Session(root.as_str(), SessionRead::Jobs));
            effects.push(Effect::Jobs(root));
            return;
        };
        let listed: HashSet<String> = list.iter().map(|job| job.id().to_owned()).collect();
        let mut next: IndexMap<String, JobInfo> = list.into_iter().map(|job| (job.id().to_owned(), job)).collect();
        for (id, change) in changes {
            match change {
                None => {
                    next.shift_remove(&id);
                }
                Some(info) if listed.contains(&id) || self.job_within(&info, &root) => {
                    next.insert(id, info);
                }
                Some(_) => {}
            }
        }
        // Replaced below, and nothing in between reads it.
        let previous = self.sessions.get_mut(&root).and_then(|session| session.job_tree.take()).unwrap_or_default();
        let stale: Vec<String> = self
            .jobs
            .iter()
            .filter(|(id, job)| !next.contains_key(*id) && (previous.contains(*id) || self.job_within(job, &root)))
            .map(|(id, _)| id.clone())
            .collect();
        for id in stale {
            if let Some(job) = self.jobs.shift_remove(&id) {
                self.log_job(&job);
            }
        }
        self.sessions.get_or_insert(&root).job_tree = Some(next.keys().cloned().collect());
        for job in next.values() {
            self.log_job(job);
        }
        self.jobs.extend(next);
        self.touch(&root, Touched::JOBS);
    }
}
