import { Handler, Logger } from "./handler";

export class HealthHandler extends Handler {
  handle(path: string): string {
    this.logger.log("health " + path);
    return "ok";
  }
}

export class EchoHandler extends Handler {
  handle(path: string): string {
    this.logger.log("echo " + path);
    return path;
  }
}

export class ConsoleLogger implements Logger {
  log(message: string): void {
    console.log(message);
  }
}

export function routeTable(logger: Logger): Map<string, Handler> {
  return new Map<string, Handler>([
    ["/health", new HealthHandler(logger)],
    ["/echo", new EchoHandler(logger)],
  ]);
}
