import { Badge } from "./Badge"
import { expect, test } from "vitest"

test("renders status", () => {
  expect(Badge().props.children).toBe("Ready")
})
