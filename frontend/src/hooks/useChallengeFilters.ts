// src/hooks/useChallengeFilters.ts
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { useLocation, useNavigate } from "react-router";

import {
  checkText,
  countFilters,
  NO_FILTERS,
  readFilters,
  writeFilters,
  type ChallengeFilters,
  type TextError,
} from "@/lib/challenge-filters";

/** How long after the last key the text becomes a search. */
const TYPING_MS = 300;

export type ChallengeFiltersState = Readonly<{
  /** To give to `useChallenges`. Always valid. */
  filters: ChallengeFilters;
  /** The value of the field, at once. */
  text: string;
  setText: (text: string) => void;
  /** Why the text is not searched: for `fieldErrorKey`. The last valid search stays. */
  textError: TextError | null;
  /** The list does not reflect the text yet. */
  isTyping: boolean;
  setFilters: (patch: Partial<Omit<ChallengeFilters, "text">>) => void;
  /** Takes out the text and every choice. The sort stays. */
  clear: () => void;
  /** How many choices are made, without the text or the sort. */
  activeCount: number;
}>;

/**
 * The filters of the list, kept in the address: a link or a reload shows the
 * same list. A change replaces the entry of the history, so that going back
 * leaves the list.
 */
export function useChallengeFilters(): ChallengeFiltersState {
  const location = useLocation();
  const navigate = useNavigate();
  const { search, hash } = location;
  const inAddress = useMemo(() => readFilters(search, hash), [search, hash]);
  // What the address is about to be: of two changes in one event, the second
  // must not undo the first.
  const latest = useRef(location);
  useEffect(() => {
    latest.current = location;
  }, [location]);

  const write = useCallback(
    (change: (current: ChallengeFilters) => ChallengeFilters) => {
      const { pathname, state, ...from } = latest.current;
      const to = writeFilters(change(readFilters(from.search, from.hash)), from);
      if (to.search === from.search && to.hash === from.hash) return;
      latest.current = { ...latest.current, ...to };
      void navigate({ pathname, ...to }, { replace: true, state });
    },
    [navigate],
  );

  // What is typed and not in the address yet.
  const [draft, setDraft] = useState<string | null>(null);
  useEffect(() => {
    if (draft === null || checkText(draft)) return;
    const timer = setTimeout(() => {
      write((current) => ({ ...current, text: draft }));
      setDraft(null);
    }, TYPING_MS);
    return () => clearTimeout(timer);
  }, [draft, write]);

  const text = draft ?? inAddress.text;
  const textError = checkText(text);
  const filters = useMemo(() => {
    const words = checkText(inAddress.text) ? "" : inAddress.text.trim();
    return { ...inAddress, text: words };
  }, [inAddress]);

  return {
    filters,
    text,
    setText: setDraft,
    textError,
    isTyping: draft !== null && textError === null,
    setFilters: (patch) => write((current) => ({ ...current, ...patch })),
    clear: () => {
      setDraft(null);
      write(({ sort, order }) => ({ ...NO_FILTERS, sort, order }));
    },
    activeCount: countFilters(inAddress),
  };
}
