import { z } from "zod";

import type { ChallengeDifficulty, CreateChallengeInput } from "@/lib/api/types";
import { isEventUrl } from "@/lib/schemas/workspace";

export const DIFFICULTIES = ["easy", "medium", "hard", "insane"] as const satisfies readonly ChallengeDifficulty[];

// As `challenge_service.rs`, which checks them again. Points are an i32 there.
const NAME_MAX = 200;
const DESCRIPTION_MAX = 20_000;
const CONNECTION_INFO_MAX = 2_000;
const POINTS_MAX = 2_147_483_647;

/** Code points, as the backend counts: an emoji is one. */
const atMost = (max: number) => (text: string) => [...text].length <= max;

/** Empty means none, which the API stores as 0. */
const isPoints = (text: string) => text === "" || (/^\d{1,10}$/.test(text) && Number(text) <= POINTS_MAX);

/** The form of a challenge. Every text is a string, empty when there is none. */
export const challengeSchema = z.object({
  name: z
    .string()
    .trim()
    .min(1, "challenges:form.nameRequired")
    .refine(atMost(NAME_MAX), { message: "errors:api.invalid_challenge_name" }),
  category: z.string().min(1, "challenges:form.categoryRequired"),
  difficulty: z.enum(DIFFICULTIES).nullable(),
  points: z.string().trim().refine(isPoints, { message: "challenges:form.pointsInvalid" }),
  // Not trimmed: the first line may be an indented block of code.
  description: z.string().refine(atMost(DESCRIPTION_MAX), { message: "errors:api.description_too_long" }),
  connection_info: z
    .string()
    .trim()
    .refine(atMost(CONNECTION_INFO_MAX), { message: "errors:api.connection_info_too_long" }),
  external_url: z.string().trim().refine(isEventUrl, { message: "errors:api.invalid_external_url" }),
});

export type ChallengeValues = z.infer<typeof challengeSchema>;

export const EMPTY_CHALLENGE: ChallengeValues = {
  name: "",
  category: "",
  difficulty: null,
  points: "",
  description: "",
  connection_info: "",
  external_url: "",
};

export function toCreateInput(values: ChallengeValues): CreateChallengeInput {
  return {
    name: values.name,
    category: values.category,
    difficulty: values.difficulty,
    points: Number(values.points),
    description: values.description || null,
    connection_info: values.connection_info || null,
    external_url: values.external_url || null,
  };
}
