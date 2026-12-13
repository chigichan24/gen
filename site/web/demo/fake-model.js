// The fake model from tools/model_bridge.py, ported to JavaScript so the
// demo runs with no network and no API key. Same answers, same order.
// One addition for the demo: "split <total> <people>" calls money#split,
// whose Cell is one a real model (Claude) wrote in an isolated session.

const CATALOG = "https://a2ui.org/specification/v1_0/catalogs/basic/catalog.json";

const surface = (components, data) => {
  const msg = { surfaceId: "main", catalogId: CATALOG, components };
  if (data !== undefined) msg.dataModel = data;
  return JSON.stringify({ version: "1.0", createSurface: msg });
};

const backButton = () => [
  { id: "back", component: "Button", child: "back_label", action: { event: { name: "home" } } },
  { id: "back_label", component: "Text", text: "Back" },
];

export function makeFakeModel(cells) {
  return function complete(system, messages) {
    if (system.startsWith("You write Cells")) {
      const id = (messages[0].content.match(/`([^`]+)`/) || [])[1];
      // Attempt n is the nth assistant reply in this Cell conversation.
      const attempt = messages.filter((m) => m.role === "assistant").length;
      const replies = cells.fake[id] || cells.recorded[id];
      if (!replies) return JSON.stringify({ cell: { instructions: "", grants: [], asm: "// the offline demo model has no Cell for " + id } });
      return replies[Math.min(attempt, replies.length - 1)];
    }
    const last = messages[messages.length - 1].content;

    if (last.startsWith("Function results:")) {
      const results = JSON.parse(last.slice("Function results:".length));
      const dice = results.find((r) => r.id === "dice#roll");
      if (dice) {
        const value = (dice.result || {}).value ?? "?";
        return surface([
          { id: "root", component: "Column", children: ["title", "card", "note", "again", "back"] },
          { id: "title", component: "Text", text: "# Dice" },
          { id: "card", component: "Card", child: "value" },
          { id: "value", component: "Text", text: "# " + value },
          { id: "note", component: "Text", variant: "caption", text: "dice#roll did not exist; it was generated as a Cell when first needed." },
          { id: "again", component: "Button", variant: "primary", child: "again_label", action: { event: { name: "suggestion", context: { text: "roll a die" } } } },
          { id: "again_label", component: "Text", text: "Roll again" },
          ...backButton(),
        ]);
      }
      const split = results.find((r) => r.id === "money#split");
      if (split) {
        const r = split.result || {};
        const body = r.each !== undefined ? `${r.each} each, ${r.remainder} left over` : r.error || split.error || "failed";
        return surface([
          { id: "root", component: "Column", children: ["title", "card", "note", "back"] },
          { id: "title", component: "Text", text: "# Split" },
          { id: "card", component: "Card", child: "value" },
          { id: "value", component: "Text", text: body },
          { id: "note", component: "Text", variant: "caption", text: "money#split is a Cell a model wrote the first time it was needed." },
          ...backButton(),
        ]);
      }
      const clock = results.find((r) => r.id === "clock#now" && r.result);
      const uptime = clock ? clock.result.uptimeMs : null;
      return surface([
        { id: "root", component: "Column", children: ["title", "body", "note", "back"] },
        { id: "title", component: "Text", text: "# Time" },
        { id: "body", component: "Text", text: uptime !== null ? `# ${(uptime / 1000).toFixed(1)} s` : "# unknown" },
        { id: "note", component: "Text", variant: "caption", text: "since boot, from the clock#now Function" },
        ...backButton(),
      ]);
    }

    let text = last;
    let action = null;
    const m = last.match(/^Intent \(A2UI action from a surface\): (.*)$/s);
    if (m) {
      action = JSON.parse(m[1]).action;
      text = (action.context || {}).text || "";
    } else {
      text = last.replace(/^Intent \(typed by the user\): /, "");
    }

    if (action && action.name === "increment") {
      const count = parseInt(action.context.count || 0, 10) + 1;
      return JSON.stringify({ version: "1.0", updateDataModel: { surfaceId: "main", path: "/count", value: count } });
    }
    if (action && action.name === "home") text = "home";

    const lowered = text.toLowerCase();
    const split = lowered.match(/split\D*(\d+)\D+(\d+)/);
    if (split) {
      return JSON.stringify({ callFunction: { id: "money#split", args: { total: +split[1], people: +split[2] } } });
    }
    if (lowered.includes("dice") || lowered.includes("die") || lowered.includes("roll")) {
      return JSON.stringify({ callFunction: { id: "dice#roll", args: {} } });
    }
    if (lowered.includes("time")) return JSON.stringify({ callFunction: { id: "clock#now", args: {} } });
    if (lowered.includes("count") || lowered.includes("tap")) {
      return surface([
        { id: "root", component: "Column", children: ["title", "card", "tap", "back"] },
        { id: "title", component: "Text", text: "# Counter" },
        { id: "card", component: "Card", child: "count" },
        { id: "count", component: "Text", text: { "@path": "/count" } },
        { id: "tap", component: "Button", variant: "primary", child: "tap_label", action: { event: { name: "increment", context: { count: { "@path": "/count" } } } } },
        { id: "tap_label", component: "Text", text: "Tap" },
        ...backButton(),
      ], { count: 0 });
    }
    if (lowered.includes("shopping")) {
      const items = ["Milk", "Eggs", "Bread"];
      const comps = [
        { id: "root", component: "Column", children: ["title", ...items.map((_, i) => `item${i}`), "back"] },
        { id: "title", component: "Text", text: "# Shopping list" },
        ...items.map((it, i) => ({ id: `item${i}`, component: "CheckBox", label: it, value: false })),
      ];
      return surface([...comps, ...backButton()]);
    }
    if (lowered === "home") {
      return surface([
        { id: "root", component: "Column", children: ["title", "body"] },
        { id: "title", component: "Text", text: "# gen" },
        { id: "body", component: "Text", text: "Type what you need on the serial console." },
      ]);
    }
    return surface([
      { id: "root", component: "Column", children: ["title", "body", "back"] },
      { id: "title", component: "Text", text: "# You asked" },
      { id: "body", component: "Text", text },
      ...backButton(),
    ]);
  };
}
