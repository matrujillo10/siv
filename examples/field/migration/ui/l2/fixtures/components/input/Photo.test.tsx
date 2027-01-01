import { Photo } from "./Photo"
import { expect, test } from "vitest"
test("renders a photo", () => expect(Photo().type).toBe("div"))
