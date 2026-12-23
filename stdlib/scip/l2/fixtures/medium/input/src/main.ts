import { EmailNotifier } from "./adapters";
import { OrderService } from "./orders";
import { AuditedStore, FileStore } from "./storage";

export function main(): void {
  const notifier = new EmailNotifier();
  const store = new AuditedStore(new FileStore("/tmp/orders"), notifier);
  const service = new OrderService(notifier, store);
  service.place("ana@example.com", 10);
}

main();
