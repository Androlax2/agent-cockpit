// Cockpit's plugin as OpenCode 2 loads it (#1492): a folder whose index.js exports
// `{ id, setup }`. It runs the OpenCode 1 plugin beside it, which filters the events and
// reads the launch brief, over OpenCode 2's event stream and its hooks on a model request.
import { CockpitBridge } from "./cockpit-opencode-plugin.js"

// OpenCode 2 does not tell a plugin its server's address. The launch passes `--port` to the
// server it starts, so an `opencode` that a tool starts has another one, or none.
const ownPort = () => process.argv[process.argv.indexOf("--port") + 1]

export default {
  id: "torlek",
  setup: async (context) => {
    const hooks = await CockpitBridge({ serverUrl: { port: ownPort() } })
    if (!hooks.event) return
    const addBrief = async (request) => {
      const output = { system: [] }
      await hooks["experimental.chat.system.transform"]({}, output)
      for (const text of output.system) request.system.push({ type: "text", text })
    }
    await context.session.hook("context", addBrief)
    // With the same system prompt, the summary's request reuses the conversation's cache.
    await context.session.hook("compaction", addBrief)
    const events = context.event.subscribe()
    void (async () => {
      for await (const event of events) await hooks.event({ event })
    })()
  },
}
