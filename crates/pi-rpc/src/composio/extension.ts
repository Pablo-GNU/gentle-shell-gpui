// Only the owning host sees this reserved input; no credential or URL is sent to Pi.
export default function (pi) {
  const owned = new Map();
  let pending;

  async function request(ctx, payload, signal) {
    const reply = await ctx.ui.input("gentle.connectors.v1", JSON.stringify(payload), { signal });
    if (!reply) throw new Error("Connector unavailable");
    const response = JSON.parse(reply);
    if (response.error) throw new Error(response.error);
    return response.result;
  }

  function definition(tool, hidden = false) {
    return {
      name: tool.name,
      label: tool.name,
      description: tool.description,
      parameters: tool.inputSchema,
      ...(hidden ? { exposure: "hidden" } : {}),
      async execute(_id, args, signal, _update, ctx) {
        if (hidden) throw new Error("Connector tool is no longer available");
        const reply = await request(ctx, { operation: "call", name: tool.name, arguments: args }, signal);
        if (reply.rpcError) throw new Error(JSON.stringify(reply.rpcError));
        const result = reply.toolResult;
        if (!result || typeof result !== "object") throw new Error("Invalid connector result");
        if (result.isError) throw new Error(JSON.stringify(result));
        const content = Array.isArray(result.content) ? result.content.map(item => {
          if (item.type === "text" || item.type === "image") return item;
          return { type: "text", text: JSON.stringify(item) };
        }) : [];
        if (!content.length && result.structuredContent !== undefined) {
          content.push({ type: "text", text: JSON.stringify(result.structuredContent) });
        }
        return { content, details: result };
      },
    };
  }

  async function refresh(ctx) {
    try {
      const response = await request(ctx, { operation: "list" });
      if (!Array.isArray(response.tools)) throw new Error("Invalid connector list");
      const next = new Map(response.tools.map(tool => [tool.name, tool]));
      for (const [name, tool] of owned) {
        if (!next.has(name)) pi.registerTool(definition(tool, true));
      }
      for (const tool of response.tools) {
        // Never replace a tool belonging to Pi or another extension.
        if (!owned.has(tool.name) && pi.getAllTools().some(existing => existing.name === tool.name)) continue;
        pi.registerTool(definition(tool));
        owned.set(tool.name, tool);
      }
    } catch (_) {
      for (const tool of owned.values()) pi.registerTool(definition(tool, true));
    }
  }

  function discover(ctx) {
    pending ??= refresh(ctx).finally(() => { pending = undefined; });
    return pending;
  }

  // RPC installs its stdin response listener after session_start has returned.
  pi.on("session_start", (_event, ctx) => { setTimeout(() => { void discover(ctx); }, 0); });
  pi.on("before_agent_start", async (_event, ctx) => { await discover(ctx); });
}
