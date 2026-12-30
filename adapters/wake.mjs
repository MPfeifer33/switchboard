// Invoke with switchboard wake ... -- node adapters/wake.mjs RUNTIME SESSION
import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { message } from "./message.mjs";

function run(program, args, options = {}) {
  // Keep command lines and chat content out of errors from execFileSync.
  try {
    return execFileSync(program, args, { stdio: ["ignore", "inherit", "inherit"], ...options });
  } catch (error) {
    throw new Error(`${program} failed (${error.code ?? error.status ?? error.signal})`);
  }
}

function deliver(runtime, session, event) {
  if (!session || session.startsWith("-") || process.argv.length !== 4) {
    throw new Error("Expected codex|opencode|t3 and an explicit session ID");
  }
  const prompt = message(event);
  switch (runtime) {
    case "codex":
      // Queue acceptance and daemon resume are distinct. Leave warnings visible.
      run("codex", ["queue", "--thread", session, "--resume", "--message", prompt]);
      break;
    case "opencode":
      run("opencode", ["run", "--session", session, prompt]);
      break;
    case "t3": {
      // T3 can interpret thread send as an answer to a pending question.
      const state = run("t3", ["thread", "show", session, "--messages", "0", "--json"], {
        stdio: ["ignore", "pipe", "inherit"], encoding: "utf8",
      });
      const { thread } = JSON.parse(state);
      if (thread?.threadId !== session || thread.pendingRequestCount !== 0 || thread.waitingForInput) {
        throw new Error("Cannot confirm T3 thread is free of pending requests. Check it before restarting wake.");
      }
      run("t3", ["thread", "send", session, "-"], { input: prompt, stdio: ["pipe", "inherit", "inherit"] });
      break;
    }
    default:
      throw new Error("Unknown runtime. Use codex, opencode or t3.");
  }
}

try {
  deliver(process.argv[2], process.argv[3], JSON.parse(readFileSync(0, "utf8")));
} catch (error) {
  console.error(error.message);
  process.exitCode = 1;
}
