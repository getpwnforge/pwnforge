// src/lib/api-error-codes.test.ts
import { AxiosError, type AxiosResponse } from "axios";
import { describe, expect, it } from "vitest";

import {
  API_ERROR_CODES,
  API_FIELD_CODES,
  ApiError,
  apiErrorKey,
  fieldErrorKey,
  toApiError,
} from "@/lib/api-error";
import i18n from "@/lib/i18n";

describe("every error code the frontend knows", () => {
  // Read from each language's own resources: `i18n.exists` would fall back
  // on English and find a key French lacks.
  const has = (lng: string, key: string) => typeof i18n.getResource(lng, "errors", key) === "string";

  it.each(["en", "fr"])("has its message in %s", (lng) => {
    const missing = API_ERROR_CODES.filter((code) => !has(lng, `api.${code}`));
    expect(missing).toEqual([]);
  });

  // 4096 is MAX_DIMENSION in the backend's avatar_service.rs, where a test
  // holds it to the same figure.
  it.each(["en", "fr"])("says in %s how large an avatar may be", (lng) => {
    expect(i18n.getResource(lng, "errors", "api.avatar_dimensions_too_large")).toContain("4096");
  });

  it.each(["en", "fr"])("has its field message in %s, the generic one included", (lng) => {
    const missing = [...API_FIELD_CODES, "invalid"].filter((code) => !has(lng, `field.${code}`));
    expect(missing).toEqual([]);
  });
});

describe("an answer without a code", () => {
  // nginx refuses a body over its limit itself, with a page in HTML.
  it("is told by its status", () => {
    const codeOf = (status: number) => {
      const response = { status, data: "<html></html>" } as AxiosResponse;
      return toApiError(new AxiosError("", undefined, undefined, undefined, response)).code;
    };
    expect(codeOf(413)).toBe("body_too_large");
    expect(codeOf(503)).toBe("service_unavailable");
    expect(codeOf(502)).toBe("internal_error");
  });
});

describe("the message keys", () => {
  it("name the code when it is known, the generic message otherwise", () => {
    expect(apiErrorKey(new ApiError("workspace_is_solo", 409))).toBe("errors:api.workspace_is_solo");
    expect(apiErrorKey(new ApiError("not_a_code_yet", 409))).toBe("errors:api.internal_error");
    expect(fieldErrorKey("invitee_named_twice")).toBe("errors:field.invitee_named_twice");
    expect(fieldErrorKey("not_a_code_yet")).toBe("errors:field.invalid");
  });
});
