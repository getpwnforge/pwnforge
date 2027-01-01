// src/lib/api-error.ts
import axios from "axios";

/** Field name -> validator codes, as returned by `AppError::Validation`. */
export type ValidationFields = Record<string, string[]>;

/**
 * Error codes the API can return, mirrored from `crates/api/src/error.rs`.
 *
 * The backend never sends a human sentence: every failure is a stable code the
 * frontend translates. Keeping the list here rather than deriving it lets us
 * fall back to a generic message for a code this build does not know yet — an
 * older frontend against a newer backend must not render a raw code.
 */
export const API_ERROR_CODES = [
  "validation_failed",
  "username_taken",
  "username_reserved",
  "admin_email_taken",
  "email_already_confirmed",
  "invalid_email",
  "email_domain_not_allowed",
  "public_signup_disabled",
  "invalid_credentials",
  "email_not_verified",
  "invalid_refresh_token",
  "password_compromised",
  "password_unchanged",
  "token_invalid",
  "token_expired",
  "token_consumed",
  "invalid_timezone",
  "email_send_failed",
  "rate_limited",
  "unauthorized",
  "not_found",
  "service_unavailable",
  "internal_error",
  "turnstile_failed",
  "invalid_body",
  "invalid_text",
  "malformed_json",
  "body_too_large",
  "unsupported_media_type",
  "legal_version_stale",
  // Teams, workspaces, invitations and avatars.
  "insufficient_role",
  "team_not_found",
  "team_name_not_sluggable",
  "team_name_reserved",
  "team_quota_reached",
  "slug_generation_failed",
  "member_not_found",
  "captain_must_transfer",
  "captain_must_delete_team",
  "target_already_captain",
  "target_pending_deletion",
  "target_is_self",
  "target_is_captain",
  "target_not_in_team",
  "target_already_in_team",
  "already_invited",
  "already_member",
  "invitation_not_found",
  "invitation_expired",
  "invitation_expiry_too_far",
  "invitation_max_uses_reached",
  "invitation_already_pending",
  "invitation_not_pending",
  "invitee_excluded",
  "invited_user_not_found",
  "workspace_not_found",
  "workspace_name_not_sluggable",
  "workspace_name_reserved",
  "workspace_limit_reached",
  "workspace_is_solo",
  "workspace_archived",
  "invalid_ownership",
  "platform_required",
  "invalid_event_url",
  "ends_before_start",
  "guest_role_above_member",
  "avatar_too_large",
  "avatar_svg_rejected",
  "avatar_unsupported_format",
  "avatar_undecodable",
  "avatar_dimensions_too_large",
  "storage_quota_exceeded",
  // Challenges, their flags, notes, tags and files.
  "challenge_not_found",
  "invalid_challenge_name",
  "challenge_name_not_sluggable",
  "challenge_name_reserved",
  "invalid_points",
  "description_too_long",
  "invalid_description",
  "connection_info_too_long",
  "invalid_connection_info",
  "invalid_external_url",
  "unknown_category",
  "challenge_quota_reached",
  "assignee_read_only",
  "challenge_locked",
  "challenge_already_solved",
  "challenge_not_solved",
  "solved_status_locked",
  "challenge_has_others_notes",
  "challenge_has_others_attachments",
  "challenge_solved_by_other",
  "flag_too_long",
  "invalid_flag",
  "flag_not_set",
  "invalid_cursor",
  "invalid_query",
  "flag_unreadable",
  "unknown_tag",
  "too_many_tags",
  "invalid_tag_name",
  "tag_quota_reached",
  "tag_not_found",
  "system_tag",
  "tag_exists",
  "note_not_found",
  "not_note_author",
  "stale_revision",
  "revision_exhausted",
  "invalid_note_title",
  "note_body_too_long",
  "invalid_note_body",
  "note_quota_reached",
  "attachment_not_found",
  "invalid_filename",
  "attachment_too_large",
  "attachment_limit_reached",
  "workspace_quota_exceeded",
  "instance_quota_exceeded",
  "size_mismatch",
  "upload_stalled",
  "too_many_transfers",
  "length_required",
  // Frontend-only: the request never reached the API.
  "network",
  // Frontend-only: a file stopped moving (see `lib/transfer`).
  "transfer_stalled",
  // Frontend-only: an empty text, where only `null` erases a flag (see `useSetFlag`).
  "flag_blank",
] as const;

export type ApiErrorCode = (typeof API_ERROR_CODES)[number];

const KNOWN_CODES: ReadonlySet<string> = new Set(API_ERROR_CODES);

/**
 * Validator codes a `validation_failed` answer can list in `fields`, by field
 * name: the `validator` rules the DTOs declare (`length`, `email`, `regex`),
 * and the codes of the backend's own checks (`uuid` for an `invited_by`
 * filter, `password_composition`, `username_reads_as_an_id`,
 * `nul_character`, `invitee_named_twice`, `invitee_required`).
 *
 * A check on the body as a whole, the two `invitee_*` codes, is listed under
 * `FORM_FIELD` rather than under one input.
 */
export const API_FIELD_CODES = [
  "length",
  "range",
  "too_many_words",
  "email",
  "regex",
  "uuid",
  "password_composition",
  "username_reads_as_an_id",
  "nul_character",
  "invitee_named_twice",
  "invitee_required",
] as const;

export type ApiFieldCode = (typeof API_FIELD_CODES)[number];

/** The `fields` key of a check on the whole body, `validator`'s own. */
export const FORM_FIELD = "__all__";

const KNOWN_FIELD_CODES: ReadonlySet<string> = new Set(API_FIELD_CODES);

/**
 * A failed API call, reduced to what a caller can act on.
 *
 * Every rejection coming out of the axios instance is one of these, including
 * network failures and non-JSON responses (a proxy returning HTML, for
 * instance). Callers therefore never have to inspect an `AxiosError`.
 */
export class ApiError extends Error {
  /** Stable backend code, or `"network"` / `"internal_error"` when there is none. */
  readonly code: string;
  /** HTTP status, or `null` when the request never got a response. */
  readonly status: number | null;
  /** Only set for `validation_failed`: field name -> validator codes. */
  readonly fields: ValidationFields | null;
  /** Only set for `rate_limited`. */
  readonly retryAfterSecs: number | null;
  /**
   * Raw upstream message, when the backend passes one through — currently only
   * the setup test-email route. Never translated, never shown to an end user:
   * it exists so an operator can read what their SMTP server actually said.
   */
  readonly detail: string | null;
  /** Returned only when login identifies an unverified account. */
  readonly resendToken: string | null;

  constructor(
    code: string,
    status: number | null,
    options?: {
      fields?: ValidationFields | null;
      retryAfterSecs?: number | null;
      detail?: string | null;
      resendToken?: string | null;
      cause?: unknown;
    },
  ) {
    super(code, options?.cause === undefined ? undefined : { cause: options.cause });
    this.name = "ApiError";
    this.code = code;
    this.status = status;
    this.fields = options?.fields ?? null;
    this.retryAfterSecs = options?.retryAfterSecs ?? null;
    this.detail = options?.detail ?? null;
    this.resendToken = options?.resendToken ?? null;
  }
}

export function isApiError(error: unknown): error is ApiError {
  return error instanceof ApiError;
}

/** Narrow helper for the common "was this a 401?" check. */
export function isUnauthorized(error: unknown): boolean {
  return isApiError(error) && error.status === 401;
}

/** Told to wait, by the API or by the proxy in front of it. */
export function isRateLimited(error: unknown): boolean {
  return isApiError(error) && error.status === 429;
}

type ErrorBody = {
  error?: unknown;
  fields?: unknown;
  retry_after_secs?: unknown;
  resend_token?: unknown;
  detail?: unknown;
};

function readErrorBody(data: unknown): ErrorBody {
  return typeof data === "object" && data !== null ? (data as ErrorBody) : {};
}

function readFields(value: unknown): ValidationFields | null {
  if (typeof value !== "object" || value === null) return null;

  const fields: ValidationFields = {};
  for (const [field, codes] of Object.entries(value)) {
    if (Array.isArray(codes)) {
      fields[field] = codes.filter((code): code is string => typeof code === "string");
    }
  }

  return Object.keys(fields).length > 0 ? fields : null;
}

/** Normalises anything axios can reject with into an {@link ApiError}. */
export function toApiError(error: unknown): ApiError {
  if (isApiError(error)) return error;

  if (!axios.isAxiosError(error)) {
    return new ApiError("internal_error", null, { cause: error });
  }

  const response = error.response;

  // No response at all: DNS failure, connection refused, CORS, timeout.
  if (!response) {
    return new ApiError("network", null, { cause: error });
  }

  const body = readErrorBody(response.data);
  // A 5xx from a reverse proxy has no JSON body — fall back on the status
  // rather than surfacing an empty code.
  const code =
    typeof body.error === "string" && body.error.length > 0
      ? body.error
      : codeFromStatus(response.status);

  return new ApiError(code, response.status, {
    fields: readFields(body.fields),
    retryAfterSecs: typeof body.retry_after_secs === "number" ? body.retry_after_secs : null,
    detail: typeof body.detail === "string" ? body.detail : null,
    resendToken: typeof body.resend_token === "string" ? body.resend_token : null,
    cause: error,
  });
}

/**
 * The same error without the request it came from: axios keeps there the body
 * sent and the answer, and one line that logs the error would print the secret.
 */
export function withoutCause({ code, status, fields, retryAfterSecs, detail, resendToken }: ApiError): ApiError {
  return new ApiError(code, status, { fields, retryAfterSecs, detail, resendToken });
}

/**
 * {@link toApiError} for a request whose answer is a file: axios then gives the
 * JSON of a refusal as a `Blob` too, and its code would be lost.
 */
export async function readBlobError(raw: unknown): Promise<ApiError> {
  const error = toApiError(raw);
  const response = axios.isAxiosError(error.cause) ? error.cause.response : undefined;
  if (!(response?.data instanceof Blob)) return error;
  try {
    response.data = JSON.parse(await response.data.text()) as unknown;
  } catch {
    return error;
  }
  return toApiError(error.cause);
}

function codeFromStatus(status: number): string {
  if (status === 401) return "unauthorized";
  if (status === 404) return "not_found";
  // The proxy's own, in HTML: the body was refused before the API saw it.
  if (status === 413) return "body_too_large";
  if (status === 429) return "rate_limited";
  if (status === 503) return "service_unavailable";
  return "internal_error";
}

/**
 * i18next key for an error, ready for `t()`.
 *
 * Unknown codes collapse to the generic message: a code this build has never
 * heard of is not something the user can act on anyway.
 */
export function apiErrorKey(error: unknown): string {
  const code = isApiError(error) ? error.code : "internal_error";
  return KNOWN_CODES.has(code) ? `errors:api.${code}` : "errors:api.internal_error";
}

/**
 * i18next key for one validator code of `ApiError.fields`, ready for `t()`:
 * `errors:field.<code>`, or the generic message for a code this build does
 * not know, for the same reason as `apiErrorKey`.
 */
export function fieldErrorKey(code: string): string {
  return KNOWN_FIELD_CODES.has(code) ? `errors:field.${code}` : "errors:field.invalid";
}
