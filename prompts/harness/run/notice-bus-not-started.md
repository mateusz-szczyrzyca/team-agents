{{agent}} ran without the tools of the bus ({{task}})
The bus of task {{task}} did not start, so the run of {{agent}} had no tool of the bus and did no work. The daemon could
not start the bus that a sandboxed run reaches through its socket. The cause is the daemon's bus, not the {{cli}} CLI or
the {{model}} model. The daemon log has the error: look for the event `bus_host_failed`.

What it said last:

{{message}}

Check the daemon log and the daemon's home, then give the task to an agent again.
