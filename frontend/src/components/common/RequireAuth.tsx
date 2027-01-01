// src/components/common/RequireAuth.tsx
import { Fragment } from "react";
import { Navigate, Outlet, useLocation } from "react-router";

import { PageLoader } from "@/components/common/PageLoader";
import { useAuth } from "@/hooks/useAuth";
import { ROUTES } from "@/lib/routes";

/**
 * Layout route that keeps signed-out visitors out of the application.
 *
 * The three-state `status` earns its keep here: redirecting while the session
 * is still being read would bounce an authenticated user to the sign-in page on
 * every page refresh, since `/auth/me` has not answered yet at first render.
 *
 * Nothing to do for an expiring session either — when the refresh is refused,
 * the axios interceptor drops the cached user, `status` turns `anonymous`, and
 * this component redirects on the next render.
 */
export function RequireAuth() {
  const { status, user } = useAuth();
  const location = useLocation();

  // Unavailable too: signed in or not is unknown, so no redirect. The
  // provider's toast says why the page waits.
  if (status === "loading" || status === "unavailable") {
    return <PageLoader />;
  }

  if (status === "anonymous") {
    // The query string included: a filtered challenge list has to come back
    // filtered once the user has signed in. Never the fragment: a mailed
    // link carries its token there, where no server sees it, and `?from=` is
    // a query string every server on the way logs.
    const from = `${location.pathname}${location.search}`;

    return <Navigate to={`${ROUTES.login}?from=${encodeURIComponent(from)}`} replace />;
  }

  // Another account gets pages of its own: what the one before typed, opened or
  // selected in them goes, as it does when signing out.
  return (
    <Fragment key={user?.id}>
      <Outlet />
    </Fragment>
  );
}
