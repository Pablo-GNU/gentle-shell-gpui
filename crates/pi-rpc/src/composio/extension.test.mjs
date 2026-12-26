// Isolated Pi API fixture; no real child, credentials, or network.
import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import { fileURLToPath } from "node:url";

const source = await readFile(fileURLToPath(new URL("./extension.ts", import.meta.url)), "utf8");
const { default: activate } = await import(`data:text/javascript;base64,${Buffer.from(source).toString("base64")}`);
const handlers = new Map();
const registered = new Map([["composio_collision", { name: "composio_collision", external: true }]]);
const pi = {
  on(name, callback) { handlers.set(name, callback); },
  registerTool(tool) { registered.set(tool.name, tool); },
  getAllTools() { return [...registered.values()]; },
};
let advertised = [
  { name: "composio_123", description: "Fixture", inputSchema: { type: "object", properties: { text: { type: "string" } } } },
  { name: "composio_collision", description: "Must not shadow", inputSchema: { type: "object" } },
];
let lastCall;
const ctx = { ui: { async input(title, input) {
  assert.equal(title, "gentle.connectors.v1");
  const request = JSON.parse(input);
  if (request.operation === "list") return JSON.stringify({ result: { tools: advertised } });
  lastCall = request;
  return JSON.stringify({ result: { toolResult: { content: [{ type: "text", text: "ok" }], structuredContent: { sent: true } } } });
} } };
activate(pi);
assert.equal(registered.size, 1, "activation must not expose fixed tools");
handlers.get("session_start")({}, ctx);
assert.equal(registered.size, 1, "startup must return before requesting the host");
await new Promise(resolve => setTimeout(resolve, 10));
assert.equal(registered.get("composio_collision").external, true);
const tool = registered.get("composio_123");
assert.deepEqual(tool.parameters, advertised[0].inputSchema);
const result = await tool.execute("id", { text: "hello" }, undefined, undefined, ctx);
assert.deepEqual(lastCall, { operation: "call", name: "composio_123", arguments: { text: "hello" } });
assert.deepEqual(result.details.structuredContent, { sent: true });
advertised = [];
await handlers.get("before_agent_start")({}, ctx);
assert.equal(registered.get("composio_123").exposure, "hidden");
advertised = [{ name: "composio_123", description: "Back", inputSchema: { type: "object" } }];
await handlers.get("before_agent_start")({}, ctx);
assert.notEqual(registered.get("composio_123").exposure, "hidden");
console.log("Composio extension fixture passed");
