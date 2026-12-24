//! Values that change with time, and those that follow them.

use super::super::run::{Leave, Run};
use super::super::value::{Args, From, Val};

/// Someone who wants to know when a value changes.
pub struct Watcher {
    pub of: Val,
    pub tell: Val,
    pub owner: Option<u64>,
    /// What it was told last.
    pub last: Val,
}

impl Run {
    pub(super) fn flow_call(&mut self, name: &str, args: &Args) -> Result<Option<Val>, Leave> {
        let work = args.last();
        Ok(Some(match (name, args.len()) {
            (
                "mutableStateOf"
                | "mutableIntStateOf"
                | "mutableFloatStateOf"
                | "mutableLongStateOf"
                | "mutableDoubleStateOf"
                | "MutableStateFlow"
                | "flowOf"
                | "MutableLiveData",
                _,
            ) => {
                let value = args.first();
                let state = Val::state(value);
                // `mutableStateOf<List<Item>>(emptyList())` says what will be in it.
                let hint = self.take_hint();
                if let (Some(ty), Some(hint)) = (args.types.first(), hint) {
                    let ty = crate::kotlin::ast::Type {
                        name: "State".into(),
                        args: vec![ty.clone()],
                        nullable: false,
                    };
                    self.fill(&state, Some(&ty), &hint, args.file);
                }
                state
            }
            ("MutableSharedFlow" | "Channel" | "emptyFlow" | "callbackFlow" | "channelFlow", _) => {
                Val::state(Val::Null)
            }
            ("derivedStateOf" | "snapshotFlow", 1) => Val::state_from(From::Work(work)),
            ("flow", 1) => {
                // The last value that it gives before it waits.
                let out = Val::state(Val::Null);
                match self.call_on(&work, Some(out.clone()), Args::default()) {
                    Ok(_) | Err(Leave::Pause(_) | Leave::Throw(_)) => {}
                    Err(leave) => return Err(leave),
                }
                out
            }
            ("combine", 2..) if work.is_function() => {
                let mut others = args.values();
                others.pop();
                Val::state_from(From::Others(others, work))
            }
            ("merge", 1..) => args.first(),
            _ => return Ok(None),
        }))
    }

    pub(super) fn flow_method(
        &mut self,
        on: &Val,
        name: &str,
        args: &Args,
    ) -> Result<Option<Val>, Leave> {
        let first = args.first();
        let work = args.last();
        Ok(Some(match (name, args.len()) {
            ("collectAsState" | "collectAsStateWithLifecycle" | "observeAsState", _) => {
                let given = args.named("initial initialValue");
                let first = given.get("initial").or(given.get("initialValue"));
                match first.filter(|value| !matches!(value, Val::Thing(_) | Val::Lib(_))) {
                    Some(first) => Val::state_from(From::Or(on.clone(), first.clone())),
                    None => on.clone(),
                }
            }
            ("stateIn", 3) => {
                let given = args.named("scope started initialValue");
                let first = given.val("initialValue");
                Val::state_from(From::Or(on.clone(), first))
            }
            (
                "asStateFlow"
                | "asSharedFlow"
                | "asLiveData"
                | "asFlow"
                | "distinctUntilChanged"
                | "flowOn"
                | "onStart"
                | "catch"
                | "conflate"
                | "debounce"
                | "buffer"
                | "shareIn"
                | "cancellable"
                | "onCompletion"
                | "retry"
                | "flowWithLifecycle"
                | "sample"
                | "filterNotNull"
                | "filter"
                | "onEach"
                | "receiveAsFlow"
                | "consumeAsFlow"
                | "distinctUntilChangedBy"
                | "stateIn"
                | "drop"
                | "take"
                | "asState",
                _,
            ) => on.clone(),
            ("map" | "mapLatest" | "mapNotNull" | "transform", 1) => {
                Val::state_from(From::Others(vec![on.clone()], work))
            }
            ("combine", 2) => Val::state_from(From::Others(vec![on.clone(), first], work)),
            ("flatMapLatest" | "flatMapConcat" | "flatMapMerge" | "switchMap", 1) => {
                Val::state_from(From::Inside(on.clone(), work))
            }
            ("first" | "firstOrNull" | "last" | "single" | "getValue" | "receive", _) => {
                return self.value_of(on).map(Some);
            }
            ("collect" | "collectLatest" | "observe" | "observeForever", _)
                if work.is_function() =>
            {
                let value = self.value_of(on)?;
                let owner = self.ui.working;
                self.ui.watchers.push(Watcher {
                    of: on.clone(),
                    tell: work.clone(),
                    owner,
                    last: value.clone(),
                });
                if !value.is_nothing() {
                    self.call(&work, Args::of(vec![value]))?;
                }
                Val::Unit
            }
            ("launchIn", _) => Val::thing("Job", Vec::new()),
            ("emit" | "tryEmit" | "send" | "trySend", 1) => {
                self.set_value(on, first.clone());
                // An event counts each time, also if it is the same as before.
                let told: Vec<Val> = self
                    .ui
                    .watchers
                    .iter_mut()
                    .filter(|one| one.of.same(on))
                    .map(|one| {
                        one.last = first.clone();
                        one.tell.clone()
                    })
                    .collect();
                for tell in told {
                    self.put_off_with(tell, None, Args::of(vec![first.clone()]), None, 0);
                }
                Val::Bool(true)
            }
            ("setValue" | "postValue" | "compareAndSet", 1..) => {
                self.set_value(on, work);
                Val::Bool(true)
            }
            ("update" | "updateAndGet" | "getAndUpdate", 1) => {
                let before = self.value_of(on)?;
                let after = self.call(&work, Args::of(vec![before.clone()]))?;
                self.set_value(on, after.clone());
                if name == "getAndUpdate" {
                    before
                } else {
                    after
                }
            }
            ("component1", 0) => return self.value_of(on).map(Some),
            _ => return Ok(None),
        }))
    }

    /// Tell those who follow a value that it has changed.
    pub fn tell_watchers(&mut self) {
        let mut all = std::mem::take(&mut self.ui.watchers);
        for one in &mut all {
            let value = match self.value_of(&one.of) {
                Ok(value) => value,
                Err(leave) => {
                    if let Leave::Throw(what) = leave {
                        self.miss(&format!("{} in a flow", what.shown()));
                    }
                    continue;
                }
            };
            if !value.same(&one.last) {
                one.last = value.clone();
                let args = Args::of(vec![value]);
                self.put_off_with(one.tell.clone(), None, args, one.owner, 0);
            }
        }
        all.append(&mut self.ui.watchers);
        self.ui.watchers = all;
    }
}
