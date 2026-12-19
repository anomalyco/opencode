//! [`replace`] and [`sweep`] on an in-memory file system that fails the changes a plan names: under Unix's rules, and
//! under Windows', where a running program can be renamed but not deleted, and the folder it is in cannot be renamed.
//! Every run checks that an upgrade lands whole, or is undone whole, or leaves the old files where its error says, and
//! that no sweep deletes a file it must keep.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::io::{self, ErrorKind};
use std::ops::Bound;
use std::path::{Path, PathBuf};

use opencode_util::bundle::SERVER;
use opencode_util::rng::SplitMix64;
use opencode_util::temp::tempdir;

use super::{CLIENT, Failure, Fs, OLD, SERVER_VERSION, SWEEP, lock, replace, sweep, sweep_if_idle};

const DIR: &str = "/install";
/// The staging folder, so its backup is `.opencode-native-old/.opencode-upgrade-1`.
const ID: &str = ".opencode-upgrade-1";
const RELEASE: [&str; 4] = [CLIENT, SERVER, SERVER_VERSION, "licenses/LICENSE"];

type Files = BTreeMap<PathBuf, String>;

#[derive(Clone, Debug, PartialEq)]
enum Node {
    Dir,
    /// Its contents, and whether a program runs from it.
    File(String, bool),
}

#[derive(Clone, Copy, Debug)]
enum Fault {
    Busy,
    Full,
    Denied,
    /// The process dies: no change after it reaches the disk.
    Crash,
}

type During = Option<(usize, Box<dyn FnOnce(&Sim)>)>;

/// `path` and everything under it, which sort together.
fn under<'a>(nodes: &'a BTreeMap<PathBuf, Node>, path: &'a Path) -> impl Iterator<Item = (&'a PathBuf, &'a Node)> {
    let from: (Bound<&Path>, Bound<&Path>) = (Bound::Included(path), Bound::Unbounded);
    nodes.range::<Path, _>(from).take_while(move |(inside, _)| inside.starts_with(path))
}

struct Sim {
    ntfs: bool,
    nodes: RefCell<BTreeMap<PathBuf, Node>>,
    /// The changes asked for so far: renames, folders made, removals and markers.
    changes: Cell<usize>,
    faults: RefCell<BTreeMap<usize, Fault>>,
    crashed: Cell<bool>,
    /// Whether writing a backup's marker failed, the one way a swap that is done leaves its backup unswept.
    unmarked: Cell<bool>,
    /// Runs before the change of its number, as another process would.
    during: RefCell<During>,
}

impl Sim {
    /// Version 1 installed and running, with the user's files, and version 2 unpacked in staging folder `ID`.
    fn new(ntfs: bool, user: &Files, faults: impl IntoIterator<Item = (usize, Fault)>) -> Sim {
        let sim = Sim {
            ntfs,
            nodes: RefCell::new(BTreeMap::from([("/".into(), Node::Dir)])),
            changes: Cell::new(0),
            faults: RefCell::new(faults.into_iter().collect()),
            crashed: Cell::new(false),
            unmarked: Cell::new(false),
            during: RefCell::new(None),
        };
        sim.put(Path::new(DIR), &version(1).into_iter().chain(user.clone()).collect());
        sim.put(&Path::new(DIR).join(ID).join("release"), &version(2));
        sim.run(&[CLIENT, SERVER], true);
        sim
    }

    fn put(&self, dir: &Path, files: &Files) {
        let mut nodes = self.nodes.borrow_mut();
        for (path, data) in files {
            let path = dir.join(path);
            for dir in path.ancestors().skip(1) {
                nodes.entry(dir.into()).or_insert(Node::Dir);
            }
            nodes.insert(path, Node::File(data.clone(), false));
        }
    }

    /// Starts or stops the programs at `names` in the install folder, wherever their files are now.
    fn run(&self, names: &[&str], running: bool) {
        let programs: Vec<String> = names.iter().map(|name| format!("{name} v1")).collect();
        for node in self.nodes.borrow_mut().values_mut() {
            if let Node::File(data, run) = node
                && programs.contains(data)
            {
                *run = running;
            }
        }
    }

    /// The files under `dir`, by their paths inside it.
    fn files(&self, dir: &Path) -> Files {
        let nodes = self.nodes.borrow();
        let files = under(&nodes, dir).filter_map(|(path, node)| match node {
            Node::File(data, _) => Some((path.strip_prefix(dir).ok()?.to_owned(), data.clone())),
            Node::Dir => None,
        });
        files.collect()
    }

    /// The release's files in the install folder.
    fn installed(&self) -> Files {
        let nodes = self.nodes.borrow();
        let file = |name: &str| match nodes.get(&Path::new(DIR).join(name))? {
            Node::File(data, _) => Some(data.clone()),
            Node::Dir => None,
        };
        RELEASE.iter().filter_map(|name| Some((name.into(), file(name)?))).collect()
    }

    /// Whether every one of `files` is still somewhere.
    fn holds(&self, files: &Files) -> bool {
        let nodes = self.nodes.borrow();
        let all: BTreeSet<&String> = nodes
            .values()
            .filter_map(|node| match node {
                Node::File(data, _) => Some(data),
                Node::Dir => None,
            })
            .collect();
        files.values().all(|data| all.contains(data))
    }

    /// What dropping a staging folder does.
    fn forget(&self, staging: &Path) {
        self.nodes.borrow_mut().retain(|path, _| !path.starts_with(staging));
    }

    fn change(&self) -> io::Result<()> {
        let number = self.changes.replace(self.changes.get() + 1);
        let during = self.during.borrow_mut().take_if(|(at, _)| *at == number);
        if let Some((_, during)) = during {
            during(self);
        }
        let fault = self.faults.borrow_mut().remove(&number);
        if self.crashed.get() || matches!(fault, Some(Fault::Crash)) {
            self.crashed.set(true);
            return Err(io::Error::other("the process died"));
        }
        match fault {
            Some(Fault::Busy) => Err(ErrorKind::ResourceBusy.into()),
            Some(Fault::Full) => Err(ErrorKind::StorageFull.into()),
            Some(_) => Err(ErrorKind::PermissionDenied.into()),
            None => Ok(()),
        }
    }

    fn is_dir(&self, path: &Path) -> bool {
        self.nodes.borrow().get(path) == Some(&Node::Dir)
    }
}

impl Fs for Sim {
    // Stricter than both platforms: nothing is renamed over an existing entry.
    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        self.change()?;
        if !self.exists(from) || !to.parent().is_some_and(|parent| self.is_dir(parent)) {
            return Err(ErrorKind::NotFound.into());
        }
        if self.exists(to) {
            return Err(ErrorKind::AlreadyExists.into());
        }
        let mut nodes = self.nodes.borrow_mut();
        let moving: Vec<PathBuf> = under(&nodes, from).map(|(path, _)| path.clone()).collect();
        let running = moving.iter().any(|path| matches!(nodes[path], Node::File(_, true)));
        if self.ntfs && nodes[from] == Node::Dir && running {
            return Err(ErrorKind::PermissionDenied.into());
        }
        for path in moving {
            let node = nodes.remove(&path).expect("listed");
            nodes.insert(to.join(path.strip_prefix(from).expect("inside")), node);
        }
        Ok(())
    }

    fn exists(&self, path: &Path) -> bool {
        self.nodes.borrow().contains_key(path)
    }

    fn list(&self, dir: &Path) -> io::Result<Vec<OsString>> {
        if !self.is_dir(dir) {
            return Err(ErrorKind::NotFound.into());
        }
        let nodes = self.nodes.borrow();
        let names = under(&nodes, dir).filter(|(path, _)| path.parent() == Some(dir));
        Ok(names.filter_map(|(path, _)| path.file_name()).map(OsString::from).collect())
    }

    fn create_dir(&self, dir: &Path) -> io::Result<()> {
        self.change()?;
        let mut nodes = self.nodes.borrow_mut();
        for dir in dir.ancestors().take_while(|dir| !nodes.contains_key(*dir)).collect::<Vec<_>>() {
            nodes.insert(dir.into(), Node::Dir);
        }
        Ok(())
    }

    // On Windows a running program stays, and so do the folders it is in.
    fn remove(&self, path: &Path) -> io::Result<()> {
        self.change()?;
        let mut nodes = self.nodes.borrow_mut();
        if !nodes.contains_key(path) {
            return Err(ErrorKind::NotFound.into());
        }
        let inside: Vec<(PathBuf, bool)> =
            under(&nodes, path).map(|(inside, node)| (inside.clone(), matches!(node, Node::File(_, true)))).collect();
        let stays: Vec<&PathBuf> =
            inside.iter().filter(|(_, running)| self.ntfs && *running).map(|(path, _)| path).collect();
        for (path, _) in &inside {
            if !stays.iter().any(|stay| stay.starts_with(path)) {
                nodes.remove(path);
            }
        }
        if stays.is_empty() { Ok(()) } else { Err(ErrorKind::PermissionDenied.into()) }
    }

    fn touch(&self, file: &Path) -> io::Result<()> {
        self.change().inspect_err(|_| self.unmarked.set(true))?;
        if !file.parent().is_some_and(|parent| self.is_dir(parent)) {
            return Err(ErrorKind::NotFound.into());
        }
        self.nodes.borrow_mut().insert(file.into(), Node::File(String::new(), false));
        Ok(())
    }
}

fn version(number: u8) -> Files {
    RELEASE.iter().map(|name| (name.into(), format!("{name} v{number}"))).collect()
}

/// Files of the user's in the install folder, which nothing may touch: theirs, a backup a failed upgrade kept, and a
/// folder that only looks temporary.
fn user() -> Files {
    let files = [("notes.txt", "the user's"), ("opencode-native-backup-0/opencode", "kept"), (".tmp-1/x", "not ours")];
    files.into_iter().map(|(path, data)| (path.into(), data.into())).collect()
}

/// Upgrades `sim` from staging folder `ID` and checks the invariants, going on through a retry or a restart. Returns
/// how many changes the upgrade asked for.
fn upgrade(sim: &Sim, user: &Files) -> usize {
    let (dir, staging) = (Path::new(DIR), Path::new(DIR).join(ID));
    let backup = dir.join(OLD).join(ID);
    let before = sim.installed();
    let result = replace(sim, dir, &staging, &staging.join("release"));
    let changes = sim.changes.get();
    sim.faults.borrow_mut().clear();
    if sim.crashed.replace(false) {
        // 5. After a crash at any step, the next upgrade's sweep loses no installed file.
        sweep(sim, dir);
        assert!(sim.holds(&before), "a sweep after a crash lost a file: {:?}", sim.files(dir));
    } else {
        match result.as_ref().map_err(|error| error.downcast_ref::<Failure>()) {
            // 1. Version 2 lands whole, and the sweeps take the old files once their programs stop.
            Ok(_) => {
                assert_eq!(sim.installed(), version(2));
                assert_eq!(sim.exists(&backup.join(SWEEP)), !sim.unmarked.get());
                cleanup(sim, &staging);
                match sim.unmarked.get() {
                    false => assert_eq!(sim.files(dir), version(2).into_iter().chain(user.clone()).collect::<Files>()),
                    true => assert!(sim.holds(&before), "an unmarked backup went"),
                }
            }
            // Failed before the swap: nothing moved.
            Err(None) => assert_eq!(sim.installed(), before),
            // 2. Undone whole, so the retry after stopping the service cannot mix the versions.
            Err(Some(failure)) if failure.restored => {
                assert_eq!(sim.installed(), before, "{failure}");
                assert_eq!(sim.files(&staging.join("release")), version(2), "{failure}");
                sim.run(&[SERVER], false);
                upgrade(sim, user);
                return changes;
            }
            // 3. What could not go back is where the error says, past the staging folder and every sweep.
            Err(Some(failure)) => {
                let installed = sim.installed();
                let displaced: Files =
                    before.into_iter().filter(|(name, data)| installed.get(name) != Some(data)).collect();
                cleanup(sim, &staging);
                let kept = sim.files(&failure.kept);
                assert!(displaced.iter().all(|(name, data)| kept.get(name) == Some(data)), "{failure}: {kept:?}");
            }
        }
    }
    // 4. No sweep touches the user's files.
    let files = sim.files(dir);
    assert!(user.iter().all(|(path, data)| files.get(path) == Some(data)), "{files:?}");
    changes
}

/// The staging folder goes, then the sweeps run: while the old programs still run, and once they stop.
fn cleanup(sim: &Sim, staging: &Path) {
    sim.forget(staging);
    sweep(sim, Path::new(DIR));
    sim.run(&[CLIENT, SERVER], false);
    sweep(sim, Path::new(DIR));
}

#[test]
fn every_single_and_double_fault_keeps_the_install_whole() {
    let locks = tempdir().unwrap();
    // The upgrade's lock, which a sweep by another process finds taken.
    let _upgrade = lock(locks.path()).unwrap();
    let user = user();
    for ntfs in [false, true] {
        let clean = Sim::new(ntfs, &user, []);
        replace(&clean, Path::new(DIR), &Path::new(DIR).join(ID), &Path::new(DIR).join(ID).join("release")).unwrap();
        let steps = clean.changes.get();
        for k in 0..steps {
            let sim = Sim::new(ntfs, &user, []);
            let locks = locks.path().to_owned();
            *sim.during.borrow_mut() = Some((
                k,
                Box::new(move |sim: &Sim| {
                    let nodes = sim.nodes.borrow().clone();
                    sweep_if_idle(sim, Path::new(DIR), &locks);
                    assert_eq!(*sim.nodes.borrow(), nodes, "a sweep during change {k} changed something");
                }),
            ));
            upgrade(&sim, &user);
            upgrade(&Sim::new(ntfs, &user, [(k, Fault::Crash)]), &user);
            for fault in [Fault::Busy, Fault::Full, Fault::Denied] {
                let sim = Sim::new(ntfs, &user, [(k, fault)]);
                let reach = upgrade(&sim, &user);
                // One fault the program lives through never leaves a mix of versions.
                assert!([version(1), version(2)].contains(&sim.installed()), "{fault:?} at change {k}");
                // A second fault at each later change, in the swap or in its undo.
                for j in (k + 1..reach).filter(|_| matches!(fault, Fault::Busy)) {
                    for second in [Fault::Denied, Fault::Crash] {
                        upgrade(&Sim::new(ntfs, &user, [(k, fault), (j, second)]), &user);
                    }
                }
            }
        }
    }
}

#[test]
fn random_faults_retries_and_restarts_keep_the_install_whole() {
    let mut rng = SplitMix64(0x0ce0_c0de);
    for _ in 0..500 {
        let mut user = user();
        if rng.below(2) == 0 {
            user.insert(Path::new(OLD).join(".opencode-upgrade-0/opencode"), "a crashed upgrade's backup".into());
        }
        for number in 0..rng.below(3) {
            user.insert(format!("user-{number}").into(), format!("the user's {number}"));
        }
        let mut faults = Vec::new();
        for change in 0..24 {
            if rng.below(4) == 0 {
                let fault = [Fault::Crash, Fault::Busy, Fault::Busy, Fault::Full, Fault::Denied][rng.below(5) as usize];
                faults.push((change, fault));
            }
        }
        upgrade(&Sim::new(rng.below(2) == 0, &user, faults), &user);
    }
}
