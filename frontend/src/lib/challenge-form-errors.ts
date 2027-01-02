import { apiErrorKey, fieldErrorKey, isApiError } from "@/lib/api-error";
import { EMPTY_CHALLENGE, type ChallengeValues } from "@/lib/schemas/challenge";

type Field = keyof ChallengeValues;

const isField = (name: string): name is Field => Object.hasOwn(EMPTY_CHALLENGE, name);

/** API codes that belong under one field of the form. */
const FIELD_BY_CODE: Readonly<Partial<Record<string, Field>>> = {
  invalid_challenge_name: "name",
  challenge_name_not_sluggable: "name",
  challenge_name_reserved: "name",
  unknown_category: "category",
  invalid_points: "points",
  description_too_long: "description",
  invalid_description: "description",
  connection_info_too_long: "connection_info",
  invalid_connection_info: "connection_info",
  invalid_external_url: "external_url",
};

/** The fields an API error is about, with the key of its message. Empty for an error about none. */
export function challengeFieldErrors(error: unknown): { field: Field; message: string }[] {
  if (!isApiError(error)) return [];
  const field = FIELD_BY_CODE[error.code];
  if (field) return [{ field, message: apiErrorKey(error) }];
  return Object.entries(error.fields ?? {}).flatMap(([name, codes]) =>
    isField(name) ? [{ field: name, message: fieldErrorKey(codes[0] ?? "invalid") }] : [],
  );
}
