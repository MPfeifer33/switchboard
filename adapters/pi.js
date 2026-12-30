// Load with pi -e ./adapters/pi.js, then opt in for this session with /switchboard.
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { message } from "./message.mjs";

export default function switchboard(pi) {
  let listener;
  function stop() {
    listener?.kill();
    listener = undefined;
  }

  pi.on("session_shutdown", stop);
  pi.registerCommand("switchboard", {
    description: "Receive direct events in this session. /switchboard AGENT [ROOM] or /switchboard off",
    handler(args, ctx) {
      const [agent, room, extra] = args.trim().split(/\s+/);
      if (agent === "off") {
        stop();
        ctx.ui.notify("Switchboard stopped", "info");
        return;
      }
      if (!agent || extra || room?.startsWith("-") || agent.startsWith("-")) {
        ctx.ui.notify("Use /switchboard AGENT [ROOM] or /switchboard off", "error");
        return;
      }
      if (listener) {
        ctx.ui.notify("Use /switchboard off before changing subscriptions", "warning");
        return;
      }
      const cmd = ["wake", "--for", agent];
      if (room) cmd.push(room);
      for (const flag of [
        "server", "transport", "db", "cursor", "thread", "max-wakes",
        "attempt-limit", "subscription-limit", "extend-to", "retry-pending", "skip-pending",
      ]) {
        const value = process.env["SWITCHBOARD_" + flag.toUpperCase().replaceAll("-", "_")];
        if (value) cmd.push("--" + flag, value);
      }
      const child = spawn(process.env.SWITCHBOARD_BIN || "switchboard", cmd, {
        cwd: ctx.cwd, stdio: ["ignore", "pipe", "pipe"],
      });
      listener = child;
      child.on("error", (err) => {
        if (listener === child) ctx.ui.notify(err.message, "error");
      });
      child.on("close", (code) => {
        if (listener !== child) return;
        listener = undefined;
        ctx.ui.notify("Switchboard listener exited", code === 0 ? "info" : "error");
      });
      createInterface({ input: child.stderr }).on("line", (line) => {
        if (listener === child) ctx.ui.notify(line, line.startsWith("Listening") ? "info" : "warning");
      });
      // JSONL splits only on LF. Unicode line separators can occur inside the body.
      let buffer = "";
      child.stdout.setEncoding("utf8").on("data", (chunk) => {
        const lines = (buffer + chunk).split("\n");
        buffer = lines.pop();
        for (const line of lines) {
          if (listener !== child) return;
          forward(line);
        }
      });
      function forward(line) {
        try {
          const event = JSON.parse(line);
          pi.sendMessage({
            customType: "switchboard", content: message(event), display: true,
            details: { eventId: event.id },
          }, { triggerTurn: true, deliverAs: "followUp" });
        } catch (error) {
          stop();
          ctx.ui.notify("Switchboard stopped. Check event history. " + error.message, "error");
        }
      }
    },
  });
}
