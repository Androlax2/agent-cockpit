// Cockpit's OpenCode plugin (crates/cockpit-opencode). A launch loads it through
// OPENCODE_CONFIG_CONTENT; the daemon writes this exact file, and its start check refuses any
// other content. It forwards the events that prove the agent's activity to
// cockpit-opencode-bridge, one at a time and in order, as JSON on its standard input. The
// bridge normalizes and reports them; this file only filters, so the per-event rules live in
// Rust (events.rs) beside their tests.
//
// It also adds the session's launch brief and task packet (`cockpit brief`, #419, #781) to
// every system prompt, so the agent sees them without asking and a compaction never drops
// them; a compaction's end reads them again, as Claude Code's and Codex's SessionStart do.
//
// It stays silent unless it runs in the server its launch started: an `opencode` a tool
// starts inherits the environment, but not the port (TORLEK_OPENCODE_PORT).
import { spawn } from "node:child_process"

// OpenCode 2 runs it through index.js, beside this file. Its events have other names, and
// what OpenCode 1 puts in one event is spread over several: `complete` adds to the end of a
// tool or a turn what it lacks.

// Must match events::FORWARDED_EVENTS.
const FORWARDED = [
  "session.created",
  "session.status",
  "permission.asked",
  "question.asked",
  "message.part.updated",
  "message.updated",
  "session.compaction.started",
  "session.compaction.ended",
  "session.compaction.failed",
  "session.execution.started",
  "session.execution.succeeded",
  "session.execution.failed",
  "session.execution.interrupted",
  "session.tool.success",
  "session.tool.failed",
  "form.created",
  "form.replied",
  "form.cancelled",
]

const DIALOGS = ["permission.asked", "question.asked", "form.created"]
const FORM_ENDS = ["form.replied", "form.cancelled"]

// How long `cockpit brief` may take before the prompt goes without it.
const BRIEF_DEADLINE_MS = 10000
// How long after a failed `cockpit brief` the next model call asks again: the hook runs before
// every model call of a turn, which must not each wait out a daemon that is down.
const BRIEF_RETRY_MS = 60000

// OpenCode's loop goes on after an assistant message that finished for these reasons.
const UNFINISHED = ["tool-calls", "unknown"]

export const CockpitBridge = async ({ serverUrl }) => {
  const bridge = process.env.TORLEK_OPENCODE_BRIDGE
  const cockpit = process.env.TORLEK_OPENCODE_COCKPIT
  const port = process.env.TORLEK_OPENCODE_PORT
  let ownPort
  try {
    ownPort = String(serverUrl.port)
  } catch {
    return {}
  }
  if (!bridge || !cockpit || !port || ownPort !== port) return {}

  // Subagents run in child sessions, each mapped to its root session. Their activity is not
  // this conversation's, but a dialog they open waits for the owner in the same terminal.
  const roots = new Map()
  const rootOf = (id) => {
    while (roots.has(id)) id = roots.get(id)
    return id
  }
  // Assistant messages whose end was forwarded: OpenCode updates a message after it ends.
  const ended = new Set()
  // OpenCode 2: the name of each tool call under way, and the tokens of each session's last
  // model call.
  const toolNames = new Map()
  const lastTokens = new Map()
  // OpenCode 2: the sessions whose turn is under way.
  const executing = new Set()
  const take = (map, key) => {
    const value = map.get(key)
    map.delete(key)
    return value
  }
  const complete = (type, properties) => {
    switch (type) {
      case "session.tool.input.started":
        toolNames.set(properties.id, properties.name)
        break
      case "session.tool.success":
      case "session.tool.failed":
        properties.name = take(toolNames, properties.id)
        break
      case "session.step.ended":
        lastTokens.set(properties.sessionID, properties.tokens)
        break
      case "session.execution.started":
        executing.add(properties.sessionID)
        lastTokens.delete(properties.sessionID)
        break
      // The count before a compaction is not the context after it.
      case "session.compaction.ended":
        lastTokens.delete(properties.sessionID)
        break
      case "session.execution.succeeded":
      case "session.execution.failed":
        properties.tokens = take(lastTokens, properties.sessionID)
        executing.delete(properties.sessionID)
        break
      case "session.execution.interrupted":
        executing.delete(properties.sessionID)
        break
    }
  }
  // A form names its session inside itself.
  const sessionOf = (properties) => properties?.sessionID ?? properties?.form?.sessionID
  let queue = Promise.resolve()

  const isForwarded = (event) => {
    // OpenCode 2 names an event's fields `data`, OpenCode 1 `properties`.
    const properties = event?.properties ?? event?.data ?? {}
    complete(event?.type, properties)
    if (!FORWARDED.includes(event?.type)) return false
    const parentID = properties.info?.parentID ?? properties.parentID
    if (event.type === "session.created" && parentID) {
      roots.set(properties.info?.id ?? properties.sessionID, parentID)
      return false
    }
    // Between turns nothing else says that the owner dealt with a form, an MCP server's say.
    if (FORM_ENDS.includes(event.type)) return ![...executing].some((id) => !roots.has(id))
    if (roots.has(sessionOf(properties))) return DIALOGS.includes(event.type)
    switch (event.type) {
      case "session.status":
        return ["busy", "idle"].includes(properties.status?.type)
      case "message.part.updated":
        return properties.part?.type === "tool" && ["completed", "error"].includes(properties.part?.state?.status)
      case "message.updated": {
        const info = properties.info ?? {}
        if (info.role !== "assistant" || !info.time?.completed || ended.has(info.id)) return false
        if (!info.error && (!info.finish || UNFINISHED.includes(info.finish))) return false
        ended.add(info.id)
        return true
      }
      default:
        return true
    }
  }

  const run = (payload) =>
    new Promise((resolve) => {
      try {
        const child = spawn(bridge, [cockpit], { stdio: ["pipe", "ignore", "ignore"] })
        child.on("error", resolve)
        child.on("close", resolve)
        child.stdin.on("error", () => {})
        child.stdin.end(payload)
      } catch {
        resolve()
      }
    })

  // What `cockpit brief` printed, asked once per context; a failed read (null) is asked again
  // once BRIEF_RETRY_MS have passed, and the prompts meanwhile go without it rather than wait.
  let brief
  let failedAt = -Infinity
  const readBrief = () =>
    new Promise((resolve) => {
      try {
        const child = spawn(cockpit, ["brief"], { stdio: ["ignore", "pipe", "ignore"] })
        const timer = setTimeout(() => child.kill("SIGKILL"), BRIEF_DEADLINE_MS)
        let text = ""
        child.stdout.setEncoding("utf8")
        child.stdout.on("data", (chunk) => {
          text += chunk
        })
        child.on("error", () => resolve(null))
        child.on("close", (code) => {
          clearTimeout(timer)
          resolve(code === 0 ? text.trim() : null)
        })
      } catch {
        resolve(null)
      }
    })

  return {
    "experimental.chat.system.transform": async (_input, output) => {
      if (brief === undefined) {
        if (Date.now() - failedAt < BRIEF_RETRY_MS) return
        brief = readBrief()
      }
      const reading = brief
      const text = await reading
      if (text === null) {
        // A compaction may have started a newer read meanwhile: only this read's failure waits.
        if (brief === reading) {
          brief = undefined
          failedAt = Date.now()
        }
        return
      }
      if (text) output.system.push(text)
    },
    event: async ({ event }) => {
      if (!isForwarded(event)) return
      // The conversation's context starts again: its step may have moved since the last read.
      if (event.type === "session.compaction.ended") brief = undefined
      const body = event.properties ?? event.data
      const sessionID = sessionOf(body)
      const forwarded = roots.has(sessionID)
        ? { ...event, properties: { ...body, sessionID: rootOf(sessionID) } }
        : event
      const payload = JSON.stringify(forwarded)
      queue = queue.then(() => run(payload))
    },
  }
}
