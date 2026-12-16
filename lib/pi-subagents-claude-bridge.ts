// Load pi-claude-bridge in every pi-subagents child session.
//
// Foreground children inherit the provider but need the bridge's hooks for
// session cwd and lifecycle. Background children do not inherit extensions
// passed as `--extension` flags and need the provider too. Registering the
// bridge as a required child extension loads it in both. Nix substitutes the
// store paths below.
import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { registerRequiredChildExtensions } from "@piSubagents@/src/api/required-child-extensions.js";

const bridgeEntry = "@piClaudeBridge@/claude-bridge/index.ts";

export default function (pi: ExtensionAPI) {
  let registration: { dispose(): void } | undefined;

  pi.on("session_start", (_event, ctx) => {
    registration?.dispose();
    registration = registerRequiredChildExtensions({
      sessionId: ctx.sessionManager.getSessionId(),
      extensions: [{ id: "claude-bridge", path: bridgeEntry }],
    });
  });

  pi.on("session_shutdown", () => {
    registration?.dispose();
    registration = undefined;
  });
}
