import { readFileSync, writeFileSync } from "fs";
import * as path from "path";
import { Notifier, Store } from "./ports";

export class FileStore implements Store {
  constructor(private readonly dir: string) {}

  private file(key: string): string {
    return path.join(this.dir, key + ".txt");
  }

  load(key: string): string {
    return readFileSync(this.file(key), "utf8");
  }

  save(key: string, value: string): void {
    writeFileSync(this.file(key), value);
  }
}

export class AuditedStore implements Store {
  constructor(
    private readonly inner: Store,
    private readonly notifier: Notifier,
  ) {}

  load(key: string): string {
    return this.inner.load(key);
  }

  save(key: string, value: string): void {
    this.inner.save(key, value);
    this.notifier.send("audit@example.com", "saved " + key);
  }
}
