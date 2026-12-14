// A deterministic streaming endpoint. Pi and the MCP server run unmodified.
import http from "node:http";

http.createServer(async (req, res) => {
  let raw = "";
  for await (const chunk of req) raw += chunk;
  const { tools, messages, model } = JSON.parse(raw);
  const tool = tools.find(t => t.function.name.endsWith("whoami"));
  if (!tool) throw Error("missing whoami in " + tools.map(t => t.function.name));
  const reply = messages.find(m => m.role === "tool");
  const delta = {role:"assistant"};
  if (!reply) {
    console.log("Discovered", tool.function.name);
    delta.tool_calls = [{index:0, id:"call_1", type:"function", function:{name:tool.function.name, arguments:"{}"}}];
  } else {
    if (!JSON.stringify(reply.content).includes(process.argv[2])) throw Error("identity mismatch");
    console.log("Verified leader ID", process.argv[2]);
    delta.content = JSON.stringify({action:"submit",evidence:"Verified identity "+process.argv[2]});
  }
  res.writeHead(200, {"Content-Type":"text/event-stream"});
  const emit = (delta, finish_reason) => res.write("data: "+JSON.stringify({
    id:"chatcmpl-test",object:"chat.completion.chunk",model,created:1234567,
    choices:[{index:0,delta,finish_reason}]
  })+"\n\n");
  emit(delta,null);
  emit({},reply?"stop":"tool_calls");
  res.end("data: [DONE]\n\n");
}).listen(8787, "127.0.0.1");
