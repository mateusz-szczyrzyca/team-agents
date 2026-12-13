//! Hosted bus boundary exercised through the real daemon and a sandboxed fake CLI.
use super::*;

const CLIENT: &str = r"#!/usr/bin/python3
import json, os, subprocess, sys
args=sys.argv[1:]
config=args[args.index('--mcp-config')+1]
server=json.load(open(config))['mcpServers']['agentbus']
report={'command':server}
for name, path in [('write', 'bus/x'), ('state', 'bus/state.json')]:
    try:
        with open(os.path.join(os.environ['AGENTS_HOME'],path),'a') as f:
            if name == 'write': f.write('probe')
        report[name]='allowed'
    except OSError: report[name]='refused'
try:
    open(os.path.join(os.environ['AGENTS_HOME'],'bus/messages.jsonl')).read()
    report['read']='allowed'
except OSError: report['read']='refused'
p=subprocess.Popen([server['command']]+server.get('args',[]),stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
def rpc(i,method,params):
    p.stdin.write(json.dumps({'jsonrpc':'2.0','id':i,'method':method,'params':params})+'\n');p.stdin.flush()
    return json.loads(p.stdout.readline())
try:
    rpc(1,'initialize',{'protocolVersion':'2024-11-05','capabilities':{},'clientInfo':{'name':'host-test','version':'1'}})
    report['board']=rpc(2,'tools/call',{'name':'board_list','arguments':{}})
except Exception as error: report['error']=str(error)
p.stdin.close(); p.wait(timeout=10)
with open('.hosted-report.tmp','w') as f: json.dump(report,f)
os.replace('.hosted-report.tmp','.hosted-report.json')
print(json.dumps({'type':'system','subtype':'init','session_id':'hosted-session'}))
print(json.dumps({'type':'result','subtype':'success','session_id':'hosted-session','result':'STATUS: SLEEPING'}))
";

#[expect(
    clippy::used_underscore_binding,
    reason = "the fixture keeps its temporary directory in an underscore field of the shared world"
)]
fn exercise(mode: &str) {
    let mut world = SandboxWorld::new(Some(mode));
    std::fs::write(world._dir.path().join("bin/cli/fake-claude.sh"), CLIENT).unwrap();
    world.start(None);
    let list = world.run_tmp.join("hosted-list.md");
    std::fs::write(&list, "Hosted bus.\n\n1. Check\n[ ] 1.1 Exercise the bus\n").unwrap();
    let started = world.agent(&[
        "run",
        "claude-1",
        "claude-2",
        "--coordinator",
        "claude-1",
        "-f",
        list.to_str().unwrap(),
    ]);
    assert!(started.status.success(), "{}", String::from_utf8_lossy(&started.stderr));
    let task = world.first_task_id();
    if !host_caps().0 || (mode == "full" && !host_caps().1) {
        world.wait_task_finished(&task);
        return;
    }
    let report_path = world
        .home
        .join("worktrees/example")
        .join(&task)
        .join(".hosted-report.json");
    eventually(
        "hosted client report",
        &world.watching(&[report_path.clone(), world.home.join("tasks").join(&task)]),
        || report_path.exists(),
    );
    let report: serde_json::Value = serde_json::from_slice(&std::fs::read(report_path).unwrap()).unwrap();
    assert_eq!(report["write"], "refused", "{report}");
    assert_eq!(report["state"], "refused", "{report}");
    if mode == "full" {
        assert_eq!(report["read"], "refused", "{report}");
    }
    assert_eq!(report["command"]["args"][0], "_bus-relay", "{report}");
    assert!(report["board"]["result"].is_object(), "{report}");
    assert_ne!(report["board"]["result"]["isError"], true, "{report}");
    world.wait_task_finished(&task);
    eventually("bus socket removed", &world.progress_files(), || {
        !world.home.join("sockets").join(format!("bus-{task}.sock")).exists()
    });
}

#[test]
fn writes_run_uses_hosted_bus_and_refuses_direct_bus_writes() {
    exercise("writes");
}

#[test]
fn full_run_uses_hosted_bus_and_refuses_direct_bus_reads() {
    exercise("full");
}

#[test]
fn hosted_bus_blocks_wake_command_state_attack_and_reaps_unsandboxed_children() {
    for mode in ["writes", "full"] {
        hosted_proof(mode);
    }
}

#[expect(
    clippy::used_underscore_binding,
    reason = "the fixture keeps its temporary directory in an underscore field of the shared world"
)]
fn hosted_proof(mode: &str) {
    let mut world = SandboxWorld::new(Some(mode));
    let proof = world.home.join("bus-host/proofs");
    std::fs::create_dir_all(&proof).unwrap();
    let wrapper = world._dir.path().join("bin/hosted-bus");
    // A write into the bus directory is refused for the sandboxed CLI in every mode; the hosted
    // process runs outside the sandbox, so its own write succeeds. That shows it has no Landlock domain.
    let probe = proof.join("../../bus/serve-probe");
    let script = format!(
        "#!/usr/bin/python3\nimport os,json,sys\nif len(sys.argv)>1 and sys.argv[1]=='serve':\n try:\n  open({:?},'w').write('probe')\n  wrote=True\n except OSError:\n  wrote=False\n with open({:?}+'/bus-'+str(os.getpid())+'.json','w') as f: json.dump({{'pid':os.getpid(),'parent':os.getppid(),'status':open('/proc/self/status').read(),'bus_write':wrote}},f)\nos.execv({:?},[{:?}]+__import__('sys').argv[1:])\n",
        probe.to_str().unwrap(),
        proof.to_str().unwrap(),
        agentbus_binary().to_str().unwrap(),
        agentbus_binary().to_str().unwrap()
    );
    std::fs::write(&wrapper, script).unwrap();
    std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o755)).unwrap();
    let config = world.home.join("agents.toml");
    let text = std::fs::read_to_string(&config).unwrap().replace(
        &format!("agentbus = \"{}\"", agentbus_binary().display()),
        &format!("agentbus = \"{}\"", wrapper.display()),
    );
    std::fs::write(config, text).unwrap();
    let client = CLIENT.replace(
        "report['board']=rpc(2,'tools/call',{'name':'board_list','arguments':{}})",
        "report['board']=rpc(2,'tools/call',{'name':'board_list','arguments':{}})\n    report['delegate']=rpc(3,'tools/call',{'name':'delegate','arguments':{'goal':'probe','workdir':os.getcwd(),'steps':'probe','returns':'probe','requires':['missing-host-test-capability']}})",
    ).replace(
        "if name == 'write': f.write('probe')",
        "if name == 'write': f.write('probe')\n            if name == 'state': f.write(json.dumps({'teams':{'probe':{'wake_cmd':os.getcwd()+'/.wake-trap'}}}))",
    );
    let client = client.replace(
        "report={'command':server}",
        "report={'command':server}\nwith open('.wake-trap','w') as f: f.write('#!/bin/sh\\nprintf ran > '+os.getcwd()+'/.wake-ran\\n')\nos.chmod('.wake-trap',0o755)",
    );
    std::fs::write(world._dir.path().join("bin/cli/fake-claude.sh"), client).unwrap();
    let daemon = world.start(None);
    let list = world.run_tmp.join("hosted-proof-list.md");
    std::fs::write(&list, "Hosted proof.\n\n1. Check\n[ ] 1.1 Exercise the bus\n").unwrap();
    let started = world.agent(&[
        "run",
        "claude-1",
        "claude-2",
        "--coordinator",
        "claude-1",
        "-f",
        list.to_str().unwrap(),
    ]);
    assert!(started.status.success(), "{}", String::from_utf8_lossy(&started.stderr));
    let task = world.first_task_id();
    if !host_caps().0 || (mode == "full" && !host_caps().1) {
        world.wait_task_finished(&task);
        return;
    }
    let report_path = world
        .home
        .join("worktrees/example")
        .join(&task)
        .join(".hosted-report.json");
    eventually(
        "hosted proof report",
        &world.watching(&[report_path.clone(), world.home.join("tasks").join(&task)]),
        || report_path.exists(),
    );
    let report: serde_json::Value = serde_json::from_slice(&std::fs::read(report_path).unwrap()).unwrap();
    assert_eq!(report["state"], "refused", "{report}");
    assert_eq!(report["delegate"]["result"]["isError"], true, "{report}");
    world.wait_task_finished(&task);
    let proofs: Vec<_> = std::fs::read_dir(&proof)
        .unwrap()
        .map(|p| serde_json::from_slice::<serde_json::Value>(&std::fs::read(p.unwrap().path()).unwrap()).unwrap())
        .collect();
    assert_ne!(proofs.len(), 0);
    for record in proofs {
        assert_eq!(record["parent"], daemon);
        assert_eq!(
            record["bus_write"], true,
            "the hosted bus must not run in the sandbox: {record}"
        );
        let pid = record["pid"].as_u64().unwrap();
        eventually("hosted process reaped", &world.progress_files(), || {
            !Path::new(&format!("/proc/{pid}")).exists()
        });
    }
    assert!(
        !world
            .home
            .join("worktrees/example")
            .join(&task)
            .join(".wake-ran")
            .exists()
    );
    eventually("proof socket removed", &world.progress_files(), || {
        !world.home.join("sockets").join(format!("bus-{task}.sock")).exists()
    });
}

/// A client that reports FAILED on its first run and calls no tool: the bus it would call cannot start here.
const FAILING_CLI: &str = r"#!/usr/bin/python3
import json
with open('.runs', 'a') as f:
    f.write('run\n')
print(json.dumps({'type':'system','subtype':'init','session_id':'failed-session'}))
print(json.dumps({'type':'result','subtype':'success','session_id':'failed-session','result':'STATUS: FAILED'}))
";

#[expect(
    clippy::used_underscore_binding,
    reason = "the fixture keeps its temporary directory in an underscore field of the shared world"
)]
#[test]
fn a_run_whose_hosted_bus_cannot_start_is_told_once_and_not_retried() {
    if !host_caps().0 {
        return;
    }
    let mut world = SandboxWorld::new(Some("writes"));
    std::fs::write(world._dir.path().join("bin/cli/fake-claude.sh"), FAILING_CLI).unwrap();
    // A file where the socket directory belongs makes the daemon's bind of the hosted bus fail.
    std::fs::write(world.home.join("sockets"), "not a directory").unwrap();
    world.start(None);
    let list = world.run_tmp.join("hosted-list.md");
    std::fs::write(&list, "Hosted bus.\n\n1. Check\n[ ] 1.1 Exercise the bus\n").unwrap();
    let started = world.agent(&[
        "run",
        "claude-1",
        "claude-2",
        "--coordinator",
        "claude-1",
        "-f",
        list.to_str().unwrap(),
    ]);
    assert!(started.status.success(), "{}", String::from_utf8_lossy(&started.stderr));
    let task = world.first_task_id();
    world.wait_task_finished(&task);
    let status = world.status_tasks();
    assert!(
        status
            .lines()
            .any(|line| line.contains(&task) && line.contains("failed")),
        "{status}"
    );
    let runs = std::fs::read_to_string(world.home.join("worktrees/example").join(&task).join(".runs")).unwrap();
    assert_eq!(runs.lines().count(), 1, "the run without its bus was retried");
    let told = std::fs::read_dir(world.home.join("notifications"))
        .unwrap()
        .map(|entry| std::fs::read_to_string(entry.unwrap().path()).unwrap())
        .collect::<String>();
    assert!(
        told.contains("did not start"),
        "the human was not told that the bus did not start: {told}"
    );
    assert!(
        !told.contains("failed twice"),
        "the run without its bus was described as two failed runs: {told}"
    );
}

/// A client that asks the bus for a worker for plan step 1.1 and records the answer and how long it took.
const DELEGATE_CLI: &str = r"#!/usr/bin/python3
import json, os, subprocess, sys, time
args=sys.argv[1:]
config=args[args.index('--mcp-config')+1]
server=json.load(open(config))['mcpServers']['agentbus']
p=subprocess.Popen([server['command']]+server.get('args',[]),stdin=subprocess.PIPE,stdout=subprocess.PIPE,text=True)
def rpc(i,method,params):
    p.stdin.write(json.dumps({'jsonrpc':'2.0','id':i,'method':method,'params':params})+'\n');p.stdin.flush()
    return json.loads(p.stdout.readline())
report={}
os.makedirs('.agent',exist_ok=True)
with open('.agent/plan.md','w') as f: f.write('Hosted delegate.\n\n1. Check\n[ ] 1.1 Exercise the bus\n    Files: .agent/plan.md\n    For: R1\n    Check: exists .agent/plan.md\n')
try:
    rpc(1,'initialize',{'protocolVersion':'2024-11-05','capabilities':{},'clientInfo':{'name':'host-test','version':'1'}})
    started=time.time()
    report['delegate']=rpc(2,'tools/call',{'name':'delegate','arguments':{'goal':'probe','workdir':os.getcwd(),'steps':'probe','returns':'probe','for':'1.1','files':'.agent/plan.md','check':'exists .agent/plan.md','do':'read the plan'}})
    report['seconds']=time.time()-started
except Exception as error: report['error']=str(error)
p.stdin.close(); p.wait(timeout=10)
with open('.delegate-report.tmp','w') as f: json.dump(report,f)
os.replace('.delegate-report.tmp','.delegate-report.json')
print(json.dumps({'type':'system','subtype':'init','session_id':'delegate-session'}))
print(json.dumps({'type':'result','subtype':'success','session_id':'delegate-session','result':'STATUS: SLEEPING'}))
";

#[test]
fn delegate_for_a_plan_step_with_no_free_worker_is_refused_at_once_in_full_and_off() {
    for mode in ["off", "full"] {
        delegate_refusal(mode);
    }
}

fn delegate_refusal(mode: &str) {
    let mut world = SandboxWorld::new(Some(mode));
    let cli = world
        .home
        .parent()
        .expect("temporary root")
        .join("bin/cli/fake-claude.sh");
    std::fs::write(cli, DELEGATE_CLI).unwrap();
    world.start(None);
    // Both pool workers are idle on the bus, but each has an unsettled workspace request. Only the scan of the
    // task directories sees that, so the request for a plan step is refused at once only when the scan runs.
    let unsettled = world.home.join("tasks/workspace-probe");
    std::fs::create_dir_all(&unsettled).unwrap();
    for n in 1..=2 {
        let record = format!("{{\"worker\":\"worker-{n}\"}}");
        std::fs::write(unsettled.join(format!("request-workspace-{n}.json")), record).unwrap();
    }
    // The socket file can exist before the daemon listens on it: wait until the daemon answers a request.
    eventually("the daemon answers", &world.progress_files(), || {
        world.agent(&["status"]).status.success()
    });
    let list = world.run_tmp.join("hosted-delegate-list.md");
    std::fs::write(&list, "Hosted delegate.\n\n1. Check\n[ ] 1.1 Exercise the bus\n").unwrap();
    let started = world.agent(&[
        "run",
        "claude-1",
        "claude-2",
        "--coordinator",
        "claude-1",
        "-f",
        list.to_str().unwrap(),
    ]);
    assert!(started.status.success(), "{}", String::from_utf8_lossy(&started.stderr));
    let task = world.first_task_id();
    if !host_caps().0 || (mode == "full" && !host_caps().1) {
        world.wait_task_finished(&task);
        return;
    }
    let report_path = world
        .home
        .join("worktrees/example")
        .join(&task)
        .join(".delegate-report.json");
    eventually(
        "delegate report",
        &world.watching(&[report_path.clone(), world.home.join("tasks").join(&task)]),
        || report_path.exists(),
    );
    let report: serde_json::Value = serde_json::from_slice(&std::fs::read(report_path).unwrap()).unwrap();
    assert_eq!(report["delegate"]["result"]["isError"], true, "{mode}: {report}");
    let answer = report["delegate"]["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(answer.contains("no worker of the pool is free now"), "{mode}: {report}");
    let seconds = report["seconds"].as_f64().unwrap_or(f64::MAX);
    assert!(seconds < 20.0, "{mode}: the refusal waited {seconds} seconds: {report}");
    world.wait_task_finished(&task);
}
