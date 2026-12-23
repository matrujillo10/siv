import * as http from "http";
import { ConsoleLogger, routeTable } from "./routes";

export function start(port: number): http.Server {
  const table = routeTable(new ConsoleLogger());
  const server = http.createServer((req, res) => {
    const handler = table.get(req.url ?? "/");
    res.end(handler ? handler.handle(req.url ?? "/") : "not found");
  });
  server.listen(port);
  return server;
}
