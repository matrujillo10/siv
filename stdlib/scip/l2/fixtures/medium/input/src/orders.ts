import { Notifier, Store } from "./ports";

export function validate(total: number): boolean {
  return total > 0;
}

export class OrderService {
  constructor(
    private readonly notifier: Notifier,
    private readonly store: Store,
  ) {}

  place(customer: string, total: number): boolean {
    if (!validate(total)) {
      return false;
    }
    this.store.save(customer, String(total));
    this.notifier.send(customer, "order placed");
    return true;
  }
}
