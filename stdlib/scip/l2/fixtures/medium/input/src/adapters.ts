import { Notifier } from "./ports";
import { render } from "./util";

export class EmailNotifier implements Notifier {
  send(to: string, body: string): void {
    console.log(render("To: {to}\n{body}", { to, body }));
  }
}

export class SmsNotifier implements Notifier {
  send(to: string, body: string): void {
    console.log(render("SMS {to}: {body}", { to, body }));
  }
}
