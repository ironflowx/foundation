use super::*;

fn summary(run: &Run) -> RunSummary {
    let event = match run.origin {
        Origin::Event(id) => Some(id),
        Origin::Input(_) => None,
    };
    RunSummary {
        id: run.id,
        sequence: run.sequence,
        function: run.function.clone(),
        code: run.code.clone(),
        status: run.status,
        event,
        created_at: run.created_at,
        created_by: run.created_by.clone(),
        due_at: run.due_at,
        execution: run.execution,
        lease_until: run.lease_until,
        lost_leases: run.lost_leases,
        steps: run.steps,
        step: run.step.clone(),
        error: run.error.as_ref().map(|error| ListedError {
            code: error.code.clone(),
            step: error.step.clone(),
        }),
        ended_at: run.ended_at,
        body_failures: run.body_failures,
    }
}

impl Model {
    async fn pages(&self, filter: &crate::RunFilter, limit: u32) {
        let matches: Vec<_> = self
            .runs
            .iter()
            .rev()
            .map(summary)
            .filter(|run| {
                filter.function.as_ref().is_none_or(|f| *f == run.function)
                    && filter.code.as_ref().is_none_or(|c| *c == run.code)
                    && filter.status.is_none_or(|s| s == run.status)
                    && filter
                        .event_id
                        .as_ref()
                        .is_none_or(|e| run.event.is_some_and(|id| id.to_string() == *e))
            })
            .collect();
        let mut cursor = None;
        let limit_width = usize::try_from(limit).unwrap();
        let count = matches.len().div_ceil(limit_width).max(1);
        for index in 0..count {
            let start = index * limit_width;
            let expected = &matches[start..(start + limit_width).min(matches.len())];
            let page = self
                .ledger
                .list_runs(filter.clone(), limit.try_into().ok(), cursor.as_deref())
                .await
                .unwrap();
            assert_eq!(
                page.runs, expected,
                "RUN-11 ListRuns {filter:?}, page {index}"
            );
            let next = (index + 1 < count)
                .then(|| format!("{}.{}", self.env.token(), expected.last().unwrap().sequence));
            assert_eq!(
                page.next, next,
                "RUN-11 page cursor {filter:?}, page {index}"
            );
            cursor = page.next;
        }
    }

    async fn queries(&self) {
        for expected in &self.runs {
            let expected = &self.expected_read(expected).await;
            let found = self.ledger.get_run(&expected.id.to_string()).await.unwrap();
            assert_eq!(
                &found, expected,
                "RUN-11 GetRun of sequence {}",
                expected.sequence
            );
        }
        for (name, expected) in &self.functions {
            assert_eq!(self.ledger.get_function(name).await.as_ref(), Ok(expected));
        }
        let listed = self
            .ledger
            .list_events(200.try_into().ok(), None, None)
            .await
            .unwrap();
        assert_eq!(listed.next, None, "one page holds the case's events");
        assert_eq!(
            listed.events.into_iter().rev().collect::<Vec<_>>(),
            self.events,
            "RUN-2/6 events"
        );
        {
            // The reads above wait for the fold. Compare state the public run queries omit.
            let conn = self.ledger.store.lock().unwrap();
            let view = ReadStore(&conn);
            let mut steps: Vec<_> = self.steps.iter().collect();
            steps.sort_unstable_by_key(|((id, position), _)| (self.run(*id).sequence, *position));
            for (&(id, position), expected) in steps {
                let found = view.step(id, position).unwrap();
                assert_eq!(
                    &found,
                    expected,
                    "RUN-3/4/5/9 step {position} of sequence {}",
                    self.run(id).sequence
                );
            }
            for (key, &id) in &self.keys {
                let expected = Some((id, self.run(id).function.clone()));
                assert_eq!(
                    view.started(key).unwrap(),
                    expected,
                    "RUN-11 StartRun key {key}"
                );
            }
        }
        self.pages(&crate::RunFilter::default(), 4).await;
        for status in [
            Status::Running,
            Status::Queued,
            Status::Failed,
            Status::Completed,
        ] {
            let filter = crate::RunFilter {
                status: Some(status),
                ..Default::default()
            };
            self.pages(&filter, 2).await;
            for name in self.functions.keys() {
                let filter = crate::RunFilter {
                    function: Some(name.clone()),
                    ..filter.clone()
                };
                self.pages(&filter, 2).await;
            }
        }
        for name in self.functions.keys() {
            let filter = crate::RunFilter {
                function: Some(name.clone()),
                ..Default::default()
            };
            self.pages(&filter, 2).await;
        }
        let codes: std::collections::BTreeSet<_> = self.runs.iter().map(|r| &r.code).collect();
        for code in codes {
            let filter = crate::RunFilter {
                code: Some(code.clone()),
                ..Default::default()
            };
            self.pages(&filter, 2).await;
            let queued = crate::RunFilter {
                status: Some(Status::Queued),
                ..filter.clone()
            };
            self.pages(&queued, 2).await;
            for name in self.functions.keys() {
                let filter = crate::RunFilter {
                    function: Some(name.clone()),
                    ..filter.clone()
                };
                self.pages(&filter, 2).await;
            }
        }
        for event in self.events.iter().filter(|e| e.name == "order.placed") {
            let filter = crate::RunFilter {
                event_id: Some(event.id.to_string()),
                ..Default::default()
            };
            self.pages(&filter, 1).await;
            for status in [Status::Completed, Status::Failed] {
                let combined = crate::RunFilter {
                    function: Some("charge".into()),
                    status: Some(status),
                    ..filter.clone()
                };
                self.pages(&combined, 1).await;
            }
        }
    }

    pub(super) async fn reopen(mut self, rebuild: bool) -> Self {
        self.opened = self.now();
        for journal in self.journals.get_mut().values_mut() {
            journal.pages.clear();
        }
        // A reopen at the last sweep's times and count is still swept whole after it.
        self.swept.set(None);
        let before = self.journals();
        self.ledger.close().await;
        if rebuild {
            std::fs::remove_file(self.dir.path().join("read.db")).unwrap();
        }
        self.ledger = Ledger::open(self.dir.path(), self.env, self.clock.clone())
            .await
            .unwrap();
        // The open folds every record before it, so its journal's last row is the last before it.
        let last: i64 = self
            .ledger
            .store
            .lock()
            .unwrap()
            .query_row("SELECT COALESCE(MAX(rowid), 0) FROM journal", [], |r| {
                r.get(0)
            })
            .unwrap();
        self.opens.push((self.opened, last));
        assert_eq!(
            self.journals(),
            before,
            "OPR-2 a reopen (rebuild: {rebuild}) keeps every journal exactly"
        );
        self
    }

    /// Every run's journal, rows and entries, read whole.
    fn journals(&self) -> Vec<(Vec<ironflowx_execution::JournalRow>, Vec<JournalEntry>)> {
        let conn = self.ledger.store.lock().unwrap();
        let view = ReadStore(&conn);
        self.runs
            .iter()
            .map(|run| view_journal(&view, run.id))
            .collect()
    }

    /// Moves the clock past the protection the last open gives a lease of `LEASE_MS`, from its
    /// time (RUN-18), for the scripted cases after a generated one, which lapse such a lease by
    /// its own deadline alone.
    pub(super) fn past_reopen(&self) {
        self.clock.set(self.now().max(plus(self.opened, LEASE_MS)));
    }

    /// Run the same claim queries with explicit clocks on both stores. Opening the rebuilt
    /// ledger would otherwise protect leases for a new interval.
    fn claim_queries(&self, opened: Timestamp, now: Timestamp) {
        let conn = self.ledger.store.lock().unwrap();
        let view = ReadStore(&conn);
        let mut pairs: Vec<_> = self
            .runs
            .iter()
            .map(|run| (run.function.clone(), run.code.clone()))
            .collect();
        pairs.sort();
        pairs.dedup();
        let absent = [("absent".to_owned(), "v1".to_owned())];
        let choices = std::iter::once(pairs.as_slice())
            .chain(pairs.iter().map(std::slice::from_ref))
            .chain(std::iter::once(absent.as_slice()));
        for choice in choices {
            let mut due: Vec<_> = self
                .runs
                .iter()
                .filter_map(|run| {
                    if !choice
                        .iter()
                        .any(|(name, code)| *name == run.function && *code == run.code)
                    {
                        return None;
                    }
                    let time = Self::due(run, opened)?;
                    Some((time, run))
                })
                .collect();
            due.sort_unstable_by_key(|(time, run)| (*time, run.sequence));
            let first = due.first().map(|(time, _)| *time);
            assert_eq!(
                view.earliest_due(choice, opened).unwrap(),
                first,
                "RUN-11 earliest due for {choice:?}"
            );
            for at in [
                now,
                first.map_or(now, |time| plus(time, -1)),
                first.unwrap_or(now),
            ] {
                let expected = due
                    .first()
                    .filter(|(time, _)| *time <= at)
                    .map(|(_, run)| *run);
                let found = view.claimable(choice, at, opened, 0).unwrap();
                assert_eq!(
                    found.as_ref(),
                    expected,
                    "RUN-11 claim query for {choice:?} at {at:?}"
                );
            }
        }
    }

    pub(super) async fn verify(self) {
        // Both stores must match the same model, page by page and including cursors.
        self.queries().await;
        let (opened, now) = (self.opened, self.now());
        self.claim_queries(opened, now);
        // Compare every stored entry, including both sides of a fork beyond the first page.
        // Runs' failures across runs, in the order the fold added them: live, from each decision,
        // then after the rebuild, from the log. A fire's run order must survive the record.
        let failures = |model: &Self| {
            let conn = model.ledger.store.lock().unwrap();
            let mut stmt = conn
                .prepare("SELECT run_id FROM journal WHERE kind = 'failed' ORDER BY rowid")
                .unwrap();
            stmt.query_map([], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap()
        };
        let failed = failures(&self);
        let rebuilt = self.reopen(true).await;
        assert_eq!(
            failures(&rebuilt),
            failed,
            "TMR-2 failures replay in their order after rebuild"
        );
        rebuilt.queries().await;
        rebuilt.claim_queries(opened, now);
        rebuilt.ledger.close().await;
        let (records, _) = log_records(rebuilt.dir.path());
        let mut records = records.into_iter();
        assert!(matches!(
            records.next(),
            Some(record::Decoded::Genesis { .. })
        ));
        for (index, expected) in rebuilt.records.into_iter().enumerate() {
            let Some(record::Decoded::Entries {
                emitted_by,
                entries,
                ..
            }) = records.next()
            else {
                panic!("RUN-2/6/11 missing record {index}: {expected:?}");
            };
            let actual = Recorded {
                time: entries.record.time,
                kinds: entries
                    .execution
                    .iter()
                    .map(|stored| {
                        let mut bytes = Vec::new();
                        ironflowx_execution::encode(stored, &mut bytes);
                        bytes[0]
                    })
                    .collect(),
                events: entries
                    .record
                    .events
                    .into_iter()
                    .map(|event| Event {
                        content_type: None,
                        sequence: event.sequence,
                        id: event.id,
                        name: event.name,
                        data: event.data,
                        metadata: event.metadata,
                        version: event.version,
                        idempotency_key: event.idempotency_key,
                        time: entries.record.time,
                        emitted_by: emitted_by.clone(),
                    })
                    .collect(),
                by: emitted_by,
            };
            assert_eq!(actual, expected, "RUN-2/6/11 record {index}");
        }
        assert_eq!(records.next(), None, "RUN-1/2/3/11 extra record");
    }
}

/// A run's journal rows and every page of its entries, read through `view` alone.
fn view_journal(
    view: &ReadStore<'_>,
    run: RunId,
) -> (Vec<ironflowx_execution::JournalRow>, Vec<JournalEntry>) {
    // A budget caps each read at one page, so the rows are read page after page.
    let mut rows: Vec<ironflowx_execution::JournalRow> = Vec::new();
    loop {
        let mut budget = ironflowx_execution::PageBudget::new(std::num::NonZeroU32::new(u32::MAX));
        let after = rows.last().map_or(0, |row| row.number);
        let page = view.journal_rows(run, None, after, &mut budget).unwrap();
        if page.is_empty() {
            break (rows, journal(view, run));
        }
        rows.extend(page);
    }
}
