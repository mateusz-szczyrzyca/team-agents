//! Byte-prefix and credential boundaries of recorded output.
use super::*;

fn call(bytes: Vec<u8>) -> Call {
    Call {
        tool: Tool::Git,
        operation: "read".to_owned(),
        args: vec![],
        dir: None,
        duration_ms: 0,
        code: Some(0),
        outcome: Outcome::Ok,
        stdout_bytes: u64::try_from(bytes.len()).unwrap(),
        stdout: bytes,
        stderr: vec![],
        stderr_bytes: 0,
    }
}

#[test]
fn invalid_utf8_is_replaced_after_cutting_original_bytes() {
    let mut record = call(vec![0xff, b'A', b'B']);
    record.sanitize(&super::super::redact::Redactor::default(), 2);
    assert_eq!(String::from_utf8(record.stdout).unwrap(), "\u{fffd}A");
    assert_eq!(record.stdout_bytes, 3);
}

#[test]
fn utf8_character_crossing_the_cut_is_lossy() {
    let mut record = call("éZ".as_bytes().to_vec());
    record.sanitize(&super::super::redact::Redactor::default(), 1);
    assert_eq!(String::from_utf8(record.stdout).unwrap(), "\u{fffd}");
}

#[test]
fn a_secret_in_the_replacement_marker_rejects_the_call() {
    let secrets = agent_core::config::Secrets::parse("github_token='RED'", 0o600).unwrap();
    let redactor = super::super::redact::Redactor::new(secrets);
    let mut record = call(b"RED".to_vec());
    assert!(!record.sanitize(&redactor, 4096));
}

#[test]
fn wire_metadata_does_not_encode_output_byte_arrays() {
    let original = call((0..=u8::MAX).collect());
    let json = serde_json::to_value(&original).unwrap();
    assert_eq!(json.get("stdout"), None);
    assert_eq!(json.get("stderr"), None);
    let decoded: Call = serde_json::from_value(json).unwrap();
    assert_eq!(decoded.stdout_bytes, 256);
    assert_eq!(decoded.stdout, Vec::<u8>::new());
    assert_eq!(decoded.stderr, Vec::<u8>::new());
}

#[test]
fn bounded_calls_of_tasks_refuse_an_oversized_payload_and_cancel_mid_decode() {
    use crate::history::{CallQuery, CallWindow, ReadError, Reader};
    use agent_core::history::MaxTextBytes;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    drop(crate::history::HistoryDb::open(&path, MaxTextBytes::default()).unwrap());
    let connection = rusqlite::Connection::open(&path).unwrap();
    let task: agent_core::ids::TaskId = "task-20261111-193001-k3x9".parse().unwrap();
    for index in 0..10 {
        connection
            .execute(
                "INSERT INTO outside_calls(at,tool,operation,args,dir,team,task,run,duration_ms,code,outcome,stdout,\
                 stdout_bytes,stderr,stderr_bytes) VALUES(?1,'git','fetch','[\"fetch\"]',NULL,NULL,?2,NULL,1,0,'ok',\
                 '',0,'',0)",
                rusqlite::params![format!("2026-11-11T19:30:{index:02}Z"), task.as_str()],
            )
            .unwrap();
    }
    connection
        .execute(
            "INSERT INTO outside_calls(at,tool,operation,args,dir,team,task,run,duration_ms,code,outcome,stdout,\
             stdout_bytes,stderr,stderr_bytes) VALUES('2026-11-11T19:31:00Z','git','fetch',?1,NULL,NULL,?2,NULL,1,0,\
             'ok','',0,'',0)",
            rusqlite::params![serde_json::to_string(&vec!["x".repeat(70_000)]).unwrap(), task.as_str()],
        )
        .unwrap();
    drop(connection);
    let reader = Reader::open(&path).unwrap();
    let query = CallQuery {
        task: None,
        run: None,
        since: None,
        until: None,
        window: CallWindow::After { after: 0, limit: 500 },
    };
    let tasks = [task];

    let error = reader
        .outside_calls_of_tasks_within(&tasks, &query, 65_536, &|| false)
        .expect_err("the oversized argument passes the budget");
    assert!(matches!(error, ReadError::TooLarge { limit: 65_536 }), "{error:?}");

    let calls = std::cell::Cell::new(0usize);
    let cancelled = || {
        calls.set(calls.get() + 1);
        calls.get() > 2
    };
    let error = reader
        .outside_calls_of_tasks_within(&tasks, &query, 1_000_000, &cancelled)
        .expect_err("the read is cancelled mid-decode");
    assert!(matches!(error, ReadError::Cancelled), "{error:?}");
}

#[test]
fn bounded_calls_refuse_an_oversized_invalid_utf8_payload_before_retrieval() {
    use crate::history::{CallQuery, CallWindow, ReadError, Reader};
    use agent_core::history::MaxTextBytes;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    drop(crate::history::HistoryDb::open(&path, MaxTextBytes::default()).unwrap());
    let connection = rusqlite::Connection::open(&path).unwrap();
    let task: agent_core::ids::TaskId = "task-20261111-193001-k3x9".parse().unwrap();
    connection
        .execute(
            "INSERT INTO outside_calls(at,tool,operation,args,dir,team,task,run,duration_ms,code,outcome,stdout,\
             stdout_bytes,stderr,stderr_bytes) VALUES('2026-11-11T19:31:00Z','git','fetch','[\"fetch\"]',NULL,NULL,\
             ?2,NULL,1,0,'ok',CAST(?1 AS TEXT),70000,'',0)",
            rusqlite::params![vec![0xffu8; 70_000], task.as_str()],
        )
        .unwrap();
    drop(connection);
    let reader = Reader::open(&path).unwrap();
    let query = CallQuery {
        task: None,
        run: None,
        since: None,
        until: None,
        window: CallWindow::After { after: 0, limit: 500 },
    };
    let tasks = [task];

    let error = reader
        .outside_calls_of_tasks_within(&tasks, &query, 65_536, &|| false)
        .expect_err("the oversized blob argument passes the budget");
    assert!(matches!(error, ReadError::TooLarge { limit: 65_536 }), "{error:?}");
}

#[test]
fn bounded_calls_refuse_an_oversized_payload_before_the_row_probe() {
    use crate::history::{CallQuery, CallWindow, ReadError, Reader};
    use agent_core::history::MaxTextBytes;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    drop(crate::history::HistoryDb::open(&path, MaxTextBytes::default()).unwrap());
    let connection = rusqlite::Connection::open(&path).unwrap();
    let task: agent_core::ids::TaskId = "task-20261111-193001-k3x9".parse().unwrap();
    connection
        .execute(
            "INSERT INTO outside_calls(at,tool,operation,args,dir,team,task,run,duration_ms,code,outcome,stdout,\
             stdout_bytes,stderr,stderr_bytes) VALUES('2026-11-11T19:31:00Z','git','fetch',?1,NULL,NULL,?2,NULL,\
             1,0,'ok','',0,'',0)",
            rusqlite::params![serde_json::to_string(&vec!["x".repeat(70_000)]).unwrap(), task.as_str()],
        )
        .unwrap();
    drop(connection);
    let reader = Reader::open(&path).unwrap();
    let query = CallQuery {
        task: None,
        run: None,
        since: None,
        until: None,
        window: CallWindow::After { after: 0, limit: 500 },
    };
    let tasks = [task];
    let calls = std::cell::Cell::new(0usize);
    let cancelled = || {
        calls.set(calls.get() + 1);
        false
    };

    let error = reader
        .outside_calls_of_tasks_within(&tasks, &query, 65_536, &cancelled)
        .expect_err("the oversized argument passes the budget");
    assert!(matches!(error, ReadError::TooLarge { limit: 65_536 }), "{error:?}");
    assert_eq!(
        calls.get(),
        1,
        "the budget check refuses before the row loop probes cancellation"
    );
}

#[test]
fn reader_takes_the_rows_of_the_task_in_the_time_and_the_window_asked() {
    use crate::history::{CallQuery, CallWindow, Reader};
    use agent_core::history::MaxTextBytes;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    drop(crate::history::HistoryDb::open(&path, MaxTextBytes::default()).unwrap());
    let connection = rusqlite::Connection::open(&path).unwrap();
    for (at, task) in [
        ("2026-11-11T19:30:01Z", "task-20261111-193001-k3x9"),
        ("2026-11-11T19:30:02Z", "task-20261111-193002-k3x9"),
        ("2026-11-11T19:30:03Z", "task-20261111-193001-k3x9"),
        ("2026-11-11T19:30:04Z", "task-20261111-193001-k3x9"),
    ] {
        connection
            .execute(
                "INSERT INTO outside_calls(at,tool,operation,args,dir,team,task,run,duration_ms,code,outcome,stdout,\
                 stdout_bytes,stderr,stderr_bytes) VALUES(?1,'git','fetch','[\"fetch\"]',NULL,NULL,?2,NULL,1,0,'ok',\
                 '',0,'',0)",
                rusqlite::params![at, task],
            )
            .unwrap();
    }
    let reader = Reader::open(&path).unwrap();
    let task: agent_core::ids::TaskId = "task-20261111-193001-k3x9".parse().unwrap();
    let query = |window, since: Option<&str>, until: Option<&str>| CallQuery {
        task: Some(task.clone()),
        run: None,
        since: since.map(|text| text.parse().unwrap()),
        until: until.map(|text| text.parse().unwrap()),
        window,
    };
    let ids = |rows: &[super::CallRow]| rows.iter().map(|row| row.id).collect::<Vec<_>>();

    let newest = reader.outside_calls(&query(CallWindow::Newest(2), None, None)).unwrap();
    assert_eq!(ids(&newest), [3, 4], "the newest two of the task, oldest first");
    let bounded = reader
        .outside_calls(&query(
            CallWindow::All,
            Some("2026-11-11T19:30:02Z"),
            Some("2026-11-11T19:30:03Z"),
        ))
        .unwrap();
    assert_eq!(
        ids(&bounded),
        [3],
        "both bounds are inclusive and the other task is left out"
    );
    let after = reader
        .outside_calls(&query(CallWindow::After { after: 1, limit: 10 }, None, None))
        .unwrap();
    assert_eq!(ids(&after), [3, 4], "only the rows after id 1 of the task");
}

#[test]
fn bounded_calls_without_a_task_filter_refuse_an_oversized_payload_before_the_row_probe() {
    use crate::history::{CallQuery, CallWindow, ReadError, Reader};
    use agent_core::history::MaxTextBytes;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.db");
    drop(crate::history::HistoryDb::open(&path, MaxTextBytes::default()).unwrap());
    let connection = rusqlite::Connection::open(&path).unwrap();
    connection
        .execute(
            "INSERT INTO outside_calls(at,tool,operation,args,dir,team,task,run,duration_ms,code,outcome,stdout,\
             stdout_bytes,stderr,stderr_bytes) VALUES('2026-11-11T19:31:00Z','git','fetch',?1,NULL,NULL,NULL,NULL,\
             1,0,'ok',CAST(?2 AS TEXT),70000,'',0)",
            rusqlite::params![
                serde_json::to_string(&vec!["x".repeat(70_000)]).unwrap(),
                vec![0xffu8; 70_000],
            ],
        )
        .unwrap();
    drop(connection);
    let reader = Reader::open(&path).unwrap();
    let query = CallQuery {
        task: None,
        run: None,
        since: None,
        until: None,
        window: CallWindow::Newest(100),
    };
    let calls = std::cell::Cell::new(0usize);
    let cancelled = || {
        calls.set(calls.get() + 1);
        false
    };

    let error = reader
        .outside_calls_within(&query, 65_536, &cancelled)
        .expect_err("the oversized payload passes the budget");
    assert!(matches!(error, ReadError::TooLarge { limit: 65_536 }), "{error:?}");
    assert_eq!(
        calls.get(),
        1,
        "the budget check refuses before the row loop probes cancellation"
    );
}
