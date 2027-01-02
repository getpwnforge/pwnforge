import { Controller, useFormContext, type FieldError as FormFieldError } from "react-hook-form";
import { useTranslation } from "react-i18next";

import { Field, FieldDescription, FieldError, FieldLabel } from "@/components/ui/field";
import { Input } from "@/components/ui/input";
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from "@/components/ui/select";
import { Textarea } from "@/components/ui/textarea";
import { useCategories } from "@/hooks/useTags";
import { DIFFICULTIES, type ChallengeValues } from "@/lib/schemas/challenge";

/** Radix Select has no empty item: this stands for "not set". */
const NO_DIFFICULTY = "none";

/** The fields of a challenge, for the form that creates one and the one that edits it. */
export function ChallengeFields() {
  const { t } = useTranslation(["challenges", "errors"]);
  const { register, control, formState: { errors } } = useFormContext<ChallengeValues>();
  const { data: categories = [] } = useCategories();

  // Messages are i18n keys, from the schema or from the API.
  const shown = (error?: FormFieldError) =>
    error ? [{ message: t(error.message ?? "errors:field.invalid") }] : undefined;

  return (
    <div className="flex flex-col gap-4">
      <Field data-invalid={!!errors.name}>
        <FieldLabel htmlFor="challenge-name">{t("challenges:form.name")}</FieldLabel>
        <Input id="challenge-name" autoComplete="off" aria-invalid={!!errors.name} {...register("name")} />
        <FieldError errors={shown(errors.name)} />
      </Field>

      <div className="grid gap-4 sm:grid-cols-3">
        <Controller
          control={control}
          name="category"
          render={({ field, fieldState }) => (
            <Field data-invalid={!!fieldState.error}>
              <FieldLabel id="challenge-category-label" htmlFor="challenge-category">
                {t("challenges:form.category")}
              </FieldLabel>
              <Select value={field.value} onValueChange={field.onChange} disabled={categories.length === 0}>
                <SelectTrigger
                  ref={field.ref}
                  id="challenge-category"
                  aria-labelledby="challenge-category-label"
                  aria-invalid={!!fieldState.error}
                  className="w-full"
                >
                  <SelectValue placeholder={t("challenges:form.categoryPlaceholder")} />
                </SelectTrigger>
                <SelectContent>
                  {categories.map(({ slug }) => (
                    <SelectItem key={slug} value={slug}>
                      {t(`challenges:categories.${slug}`, { defaultValue: slug })}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
              <FieldError errors={shown(fieldState.error)} />
            </Field>
          )}
        />

        <Controller
          control={control}
          name="difficulty"
          render={({ field }) => (
            <Field>
              <FieldLabel id="challenge-difficulty-label" htmlFor="challenge-difficulty">
                {t("challenges:form.difficulty")}
              </FieldLabel>
              <Select
                value={field.value ?? NO_DIFFICULTY}
                onValueChange={(value) => field.onChange(value === NO_DIFFICULTY ? null : value)}
              >
                <SelectTrigger
                  ref={field.ref}
                  id="challenge-difficulty"
                  aria-labelledby="challenge-difficulty-label"
                  className="w-full"
                >
                  <SelectValue />
                </SelectTrigger>
                <SelectContent>
                  {[NO_DIFFICULTY, ...DIFFICULTIES].map((level) => (
                    <SelectItem key={level} value={level}>
                      {t(`challenges:difficulty.${level}`)}
                    </SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </Field>
          )}
        />

        <Field data-invalid={!!errors.points}>
          <FieldLabel htmlFor="challenge-points">{t("challenges:form.points")}</FieldLabel>
          <Input
            id="challenge-points"
            inputMode="numeric"
            autoComplete="off"
            placeholder="0"
            aria-invalid={!!errors.points}
            {...register("points")}
          />
          <FieldError errors={shown(errors.points)} />
        </Field>
      </div>

      <Field data-invalid={!!errors.description}>
        <FieldLabel htmlFor="challenge-description">{t("challenges:form.description")}</FieldLabel>
        <Textarea
          id="challenge-description"
          // A fixed height: a long statement scrolls instead of stretching the form.
          className="field-sizing-fixed h-36 min-h-36"
          aria-invalid={!!errors.description}
          aria-describedby="challenge-description-hint"
          {...register("description")}
        />
        <FieldDescription id="challenge-description-hint">{t("challenges:form.descriptionHint")}</FieldDescription>
        <FieldError errors={shown(errors.description)} />
      </Field>

      <Field data-invalid={!!errors.connection_info}>
        <FieldLabel htmlFor="challenge-connection">{t("challenges:form.connectionInfo")}</FieldLabel>
        <Textarea
          id="challenge-connection"
          spellCheck={false}
          placeholder="nc chall.example.org 1337"
          className="field-sizing-fixed h-16 font-mono"
          aria-invalid={!!errors.connection_info}
          {...register("connection_info")}
        />
        <FieldError errors={shown(errors.connection_info)} />
      </Field>

      <Field data-invalid={!!errors.external_url}>
        <FieldLabel htmlFor="challenge-url">{t("challenges:form.externalUrl")}</FieldLabel>
        <Input
          id="challenge-url"
          type="url"
          inputMode="url"
          autoComplete="off"
          spellCheck={false}
          placeholder="https://"
          aria-invalid={!!errors.external_url}
          {...register("external_url")}
        />
        <FieldError errors={shown(errors.external_url)} />
      </Field>
    </div>
  );
}
