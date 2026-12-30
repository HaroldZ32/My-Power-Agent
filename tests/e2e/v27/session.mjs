// A private test socket keeps this exact CLI session open as the disposable
// account changes. No channel credential, model prompt or host log is relayed.
import { createConnection } from "node:net";
import { createInterface } from "node:readline";

export async function session(tools, execute) {
  const socket = createConnection(process.env.V27_SESSION_SOCKET);
  const input = createInterface({ input: socket });
  const send = (data) => socket.write(JSON.stringify(data) + "\n");
  try {
    send(tools);
    for await (const line of input) {
      const { id, name, args } = JSON.parse(line);
      if (!tools.includes(name)) throw new Error("missing tool");
      const result = await execute(id, name, args);
      // DSH adds a UI prefix to failure content. Its canonical error carries
      // the original MCP body, which must still parse and match the test.
      const text = result.isError && result.error
        ? result.error.message
        : result.content.find((part) => part.type === "text").text;
      send({ id, reply: JSON.parse(text) });
    }
  } finally {
    socket.end();
  }
}
