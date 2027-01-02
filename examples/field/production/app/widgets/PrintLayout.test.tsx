import { PrintLayout } from "./PrintLayout"
import { expect, test } from "vitest"

test("labels the print view", () => {
  expect(PrintLayout().props.children).toBe("Contact sheet")
})
