// src/hooks/useChallengeCreation.ts
import { useRef } from "react";
import { useLocation, useMatch, useNavigate, type To } from "react-router";

import { CHALLENGE_CREATE_ROUTE_MATCH, ROUTES } from "@/lib/routes";

/** What the link leaves in the history entry it opens: the list it came from. */
type FromList = { list?: string } | null;

/**
 * The dialog that creates a challenge, open at `/challenges/new` over the
 * list. Its address keeps the filters of the list, the text after the `#`
 * included, and closing it gives them back.
 *
 * ```tsx
 * const creation = useChallengeCreation(workspace.slug);
 * <Link {...creation.link}>…</Link>
 * <Dialog open={creation.isOpen} onOpenChange={(open) => !open && creation.close()}>
 * ```
 */
export function useChallengeCreation(slug: string): Readonly<{
  isOpen: boolean;
  /** To spread on a `<Link>` of the list. */
  link: { to: To; state: unknown };
  close: () => void;
}> {
  const location = useLocation();
  const navigate = useNavigate();
  const isOpen = useMatch(CHALLENGE_CREATE_ROUTE_MATCH) !== null;
  const closed = useRef<string | null>(null);
  const { key, search, hash } = location;

  function close() {
    // A second click before the address changes would go back twice, out of the list.
    if (!isOpen || closed.current === key) return;
    closed.current = key;
    const from = location.state as FromList;
    // Going back leaves the history as it was. Only when the list is surely
    // the entry before: a shared link, or one opened in a tab, has none.
    if (from?.list === search + hash) void navigate(-1);
    else void navigate({ pathname: ROUTES.challenges(slug), search, hash }, { replace: true });
  }

  return {
    isOpen,
    link: {
      to: { pathname: ROUTES.challengeCreate(slug), search, hash },
      state: { list: search + hash } satisfies FromList,
    },
    close,
  };
}
