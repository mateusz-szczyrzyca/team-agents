//! Hosted bus boundary exercised through the real daemon and a sandboxed fake CLI.
use super::*;

const CLIENT: &str = r#"#!/usr/bin/python3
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
with open('.hosted-report.json','w') as f: json.dump(report,f)
print(json.dumps({'type':'system','subtype':'init','session_id':'hosted-session'}))
print(json.dumps({'type':'result','subtype':'success','session_id':'hosted-session','result':'STATUS: SLEEPING'}))
"#;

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
    eventually("hosted client report", || report_path.exists());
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
    eventually("bus socket removed", || {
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
