// Compile inside the temporary test home. The catalog's original arguments are
// deliberately ignored. No PATH search or external Agent is used.
using System;
using System.Collections.Generic;
using System.IO;
using System.Threading;
using System.Web.Script.Serialization;

static class SyntheticAgent {
    static int Main() {
        string root = AppDomain.CurrentDomain.BaseDirectory;
        string agent = Environment.GetEnvironmentVariable("ACP_TEST_AGENT");
        if (!File.Exists(Path.Combine(root, "test-home")) || String.IsNullOrEmpty(agent)) return 1;
        string run = Path.Combine(root, "events", Guid.NewGuid().ToString("N"));
        using (var lease = File.Open(run + ".lease", FileMode.CreateNew, FileAccess.Write, FileShare.None))
        using (var deadline = new Timer(_ => Environment.Exit(90), null, 30000, Timeout.Infinite)) {
            int alive = 0;
            foreach (var f in Directory.EnumerateFiles(Path.GetDirectoryName(run), "*.lease")) {
                try { using (File.Open(f, FileMode.Open, FileAccess.Read, FileShare.None)) {} }
                catch (IOException e) {
                    if ((e.HResult & 65535) != 32) throw;
                    alive++;
                }
            }
            File.WriteAllText(run + ".start", agent + " " + alive);
            var json = new JavaScriptSerializer();
            string line;
            while ((line = Console.ReadLine()) != null) {
                var frame = json.Deserialize<Dictionary<string, object>>(line);
                if (!frame.ContainsKey("id") || !frame.ContainsKey("method")) continue;
                string method = (string)frame["method"];
                if (method == "initialize") {
                    File.WriteAllText(run + ".blocked", "");
                    while (File.Exists(Path.Combine(root, "hold"))) Thread.Sleep(5);
                }
                object result = new {};
                if (method == "initialize") result = new {
                    protocolVersion = 1, agentCapabilities = new { sessionCapabilities = new { close = new {}, delete = new {} } }
                };
                if (method == "session/new") result = new { sessionId = "sample" };
                Console.WriteLine(json.Serialize(new { jsonrpc = "2.0", id = frame["id"], result }));
                if (method == "session/new") Console.WriteLine(json.Serialize(new {
                    jsonrpc = "2.0", method = "session/update", @params = new {
                        sessionId = "sample", update = new { sessionUpdate = "available_commands_update",
                            availableCommands = new [] { new { name = "canary", description = "Synthetic ACP command" } } }
                    }
                }));
            }
        }
        return 0;
    }
}
