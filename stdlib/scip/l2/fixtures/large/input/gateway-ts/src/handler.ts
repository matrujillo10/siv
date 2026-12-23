export interface Logger {
  log(message: string): void;
}

export abstract class Handler {
  constructor(protected readonly logger: Logger) {}

  abstract handle(path: string): string;

  describe(): string {
    return this.constructor.name;
  }
}
