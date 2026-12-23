export interface Notifier {
  send(to: string, body: string): void;
}

export interface Store {
  load(key: string): string;
  save(key: string, value: string): void;
}
