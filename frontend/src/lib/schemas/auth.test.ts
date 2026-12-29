import { describe, expect, it } from "vitest";

import { usernameRule } from "@/lib/schemas/auth";

describe("usernameRule", () => {
  it("refuses a name that reads as an account id, as the backend does", () => {
    const id = "019b6a0000007000800000000000abcd";
    for (const name of [id, id.toUpperCase()]) {
      const result = usernameRule.safeParse(name);
      expect(result.success).toBe(false);
      expect(result.error?.issues[0]?.message).toBe("auth:validation.usernameAccountId");
    }
  });

  it("takes a name that only comes close", () => {
    expect(usernameRule.safeParse("019b6a0000007000800000000000abc").success).toBe(true);
    expect(usernameRule.safeParse("g19b6a0000007000800000000000abcd").success).toBe(true);
  });
});
