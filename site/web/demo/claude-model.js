// The Claude backend, as in tools/model_bridge.py, called from the
// browser with the visitor's own API key. The worker blocks on a
// synchronous request, the way the kernel blocks on the host bridge.
// Raw HTTP rather than the SDK because a Worker can only block on a
// synchronous XMLHttpRequest; the request mirrors model_bridge.py.

export function claudeComplete({ key, modelId }, system, messages) {
  const xhr = new XMLHttpRequest();
  xhr.open("POST", "https://api.anthropic.com/v1/messages", false);
  xhr.setRequestHeader("content-type", "application/json");
  xhr.setRequestHeader("x-api-key", key);
  xhr.setRequestHeader("anthropic-version", "2023-06-01");
  xhr.setRequestHeader("anthropic-dangerous-direct-browser-access", "true");
  xhr.setRequestHeader("anthropic-beta", "server-side-fallback-2026-07-01");
  xhr.send(JSON.stringify({
    model: modelId,
    max_tokens: 16000,
    system,
    messages,
    output_config: { effort: "low" }, // a screen per tap: favour latency
    fallbacks: "default",
  }));
  let body = {};
  try {
    body = JSON.parse(xhr.responseText);
  } catch {}
  if (xhr.status !== 200) {
    const why = (body.error && body.error.message) || xhr.statusText || "network error";
    throw new Error(`Claude API ${xhr.status}: ${why}`);
  }
  if (body.stop_reason === "refusal") throw new Error("the model declined this request");
  return (body.content || []).filter((b) => b.type === "text").map((b) => b.text).join("");
}
