import { useQuery } from "@tanstack/react-query";
import { useState, type ReactNode } from "react";
import { useTranslation } from "react-i18next";
import { Link } from "react-router";
import { CheckCircle2, MailCheck, XCircle } from "lucide-react";

import { previewEmail } from "@/api/auth";
import { FormError } from "@/components/common/FormError";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { OptionCard } from "@/components/ui/option-card";
import { Spinner } from "@/components/ui/spinner";
import { useAuth } from "@/hooks/useAuth";
import { useLinkToken } from "@/hooks/useLinkToken";
import { useMutation } from "@/hooks/useMutation";
import { usePageTitle } from "@/hooks/usePageTitle";
import { apiErrorKey, isApiError } from "@/lib/api-error";
import { ROUTES } from "@/lib/routes";
import type { EmailPreview } from "@/types/api";

const TONES = {
  success: "bg-success-soft text-success-text",
  danger: "bg-danger-soft text-danger-text",
  neutral: "bg-muted text-muted-foreground",
};

function Panel({
  tone,
  icon,
  title,
  children,
}: Readonly<{ tone: keyof typeof TONES; icon: ReactNode; title: string; children: ReactNode }>) {
  return (
    <div className="flex flex-col items-center gap-4 text-center">
      <div className={`flex size-11 items-center justify-center rounded-full [&_svg]:size-5 ${TONES[tone]}`}>
        {icon}
      </div>
      <h1 className="text-page font-semibold tracking-hero wrap-anywhere">{title}</h1>
      {children}
    </div>
  );
}

function Text({ children }: Readonly<{ children: ReactNode }>) {
  return <p className="text-sm text-muted-foreground">{children}</p>;
}

function LoginLink({ label, variant }: Readonly<{ label: string; variant?: "secondary" }>) {
  return (
    <Button asChild size="lg" variant={variant} className="w-full">
      <Link to={ROUTES.login}>{label}</Link>
    </Button>
  );
}

/** The link leads nowhere: unknown, or for an address another account confirmed. */
function Unavailable({ error }: Readonly<{ error: unknown }>) {
  const { t } = useTranslation(["auth", "errors"]);
  return (
    <Panel tone="danger" icon={<XCircle />} title={t("auth:confirmEmail.error.title")}>
      <Text>{error ? t(apiErrorKey(error)) : t("auth:confirmEmail.error.missingToken")}</Text>
      <LoginLink label={t("auth:confirmEmail.error.backToLogin")} variant="secondary" />
    </Panel>
  );
}

function Confirmed({ username }: Readonly<{ username: string }>) {
  const { t } = useTranslation(["auth"]);
  return (
    <Panel tone="success" icon={<CheckCircle2 />} title={t("auth:confirmEmail.success.title")}>
      <Text>{t("auth:confirmEmail.success.description", { username })}</Text>
      <LoginLink label={t("auth:confirmEmail.success.backToLogin")} />
    </Panel>
  );
}

/** Answers to a confirmation that say the link itself is over, not the account's chance. */
const SPENT_LINK_CODES = new Set(["token_expired", "token_consumed"]);
const isSpent = (error: unknown) => isApiError(error) && SPENT_LINK_CODES.has(error.code);
const isTaken = (error: unknown) => isApiError(error) && error.code === "email_already_confirmed";

/** Longer than any username, so it is never one of the accounts listed. */
const UNLISTED = "an account that is not in the list";

/** One card per account, none chosen in advance, and a field for one the list has no room for. */
function AccountPicker({
  preview,
  choice,
  onChoice,
  typed,
  onTyped,
  disabled,
}: Readonly<{
  preview: EmailPreview;
  choice: string;
  onChoice: (choice: string) => void;
  typed: string;
  onTyped: (username: string) => void;
  disabled: boolean;
}>) {
  const { t } = useTranslation(["auth", "common"]);
  return (
    <fieldset className="flex w-full flex-col gap-2 text-left" disabled={disabled}>
      <legend className="mb-2 text-sm text-muted-foreground">
        {t("auth:confirmEmail.prompt.several")}
      </legend>
      {[preview.account, ...preview.others].map(({ username }) => (
        <OptionCard
          key={username}
          name="account"
          value={username}
          checked={choice === username}
          onChange={onChoice}
          title={username}
        />
      ))}
      {preview.more ? (
        <OptionCard
          name="account"
          value={UNLISTED}
          checked={choice === UNLISTED}
          onChange={onChoice}
          title={t("auth:confirmEmail.prompt.unlisted")}
        />
      ) : null}
      {choice === UNLISTED ? (
        <Input
          aria-label={t("common:fields.handleOrNickname")}
          autoComplete="username"
          maxLength={32}
          value={typed}
          onChange={(event) => onTyped(event.target.value)}
        />
      ) : null}
    </fieldset>
  );
}

/**
 * Names the account and waits for a decision. Anyone can register with anyone's
 * address, so whoever reads the mail may know nothing of the account: confirming it
 * would hand their address to a stranger.
 */
function Choice({ token, preview }: Readonly<{ token: string; preview: EmailPreview }>) {
  const { t } = useTranslation(["auth"]);
  const { confirmEmail, resendVerification } = useAuth();
  const confirm = useMutation({ mutationFn: confirmEmail });
  const resend = useMutation({ mutationFn: resendVerification });
  const several = preview.others.length > 0;
  const [choice, setChoice] = useState(several ? "" : preview.account.username);
  const [typed, setTyped] = useState("");

  const username = choice === UNLISTED ? typed.trim() : choice;
  const usable = preview.usable && !isSpent(confirm.error);
  const act = usable ? confirm : resend;
  const isPending = confirm.isPending || resend.isPending;

  if (confirm.isSuccess) return <Confirmed username={username} />;
  if (isTaken(confirm.error)) return <Unavailable error={confirm.error} />;
  if (resend.isSuccess) {
    return (
      <Panel tone="success" icon={<MailCheck />} title={t("auth:confirmEmail.resent.title")}>
        <Text>{t("auth:confirmEmail.resent.description", { username })}</Text>
        <LoginLink label={t("auth:confirmEmail.error.backToLogin")} variant="secondary" />
      </Panel>
    );
  }

  const label = usable ? "auth:confirmEmail.prompt.confirm" : "auth:confirmEmail.prompt.resend";
  return (
    <Panel
      tone="neutral"
      icon={<MailCheck />}
      title={
        several
          ? t("auth:confirmEmail.prompt.titleSeveral")
          : t("auth:confirmEmail.prompt.title", { username })
      }
    >
      <Text>
        {t("auth:confirmEmail.prompt.description", { username: preview.account.username })}
      </Text>
      <p className="text-sm font-medium">{t("auth:confirmEmail.prompt.warning")}</p>
      {several ? (
        <AccountPicker
          preview={preview}
          choice={choice}
          onChoice={setChoice}
          typed={typed}
          onTyped={setTyped}
          disabled={isPending}
        />
      ) : null}
      {usable ? null : <Text>{t("auth:confirmEmail.prompt.spent")}</Text>}
      {act.isError ? <FormError error={act.error} /> : null}
      <Button
        type="button"
        size="lg"
        className="h-auto min-h-10 w-full whitespace-normal wrap-anywhere"
        disabled={isPending || username === ""}
        onClick={() => act.mutate({ token, username })}
      >
        {isPending ? <Spinner /> : null}
        {username === "" ? t("auth:confirmEmail.prompt.choose") : t(label, { username })}
      </Button>
    </Panel>
  );
}

function ConfirmEmail({ token }: Readonly<{ token: string }>) {
  const { t } = useTranslation(["auth"]);
  const preview = useQuery({
    queryKey: ["auth", "email", "preview", token],
    queryFn: () => previewEmail(token),
    // Read once: the list must not change under the reader's eyes, and the
    // token is not worth keeping in the cache.
    staleTime: Infinity,
    gcTime: 0,
  });

  if (preview.isPending) {
    return (
      <div className="flex justify-center py-6">
        <Spinner aria-label={t("auth:confirmEmail.loading")} />
      </div>
    );
  }
  if (preview.isError) return <Unavailable error={preview.error} />;
  if (preview.data.confirmed) return <Confirmed username={preview.data.account.username} />;
  return <Choice token={token} preview={preview.data} />;
}

/**
 * Where the link of a verification mail lands. Loading it confirms nothing, whatever runs the
 * page: a mail gateway that follows links stops at the preview. The confirmation goes out on a
 * click, with the name of the account that was on screen.
 */
export function ConfirmEmailPage() {
  const { t } = useTranslation(["auth"]);
  const token = useLinkToken();
  usePageTitle(t("auth:confirmEmail.tabTitle"));

  return token ? <ConfirmEmail token={token} /> : <Unavailable error={null} />;
}
