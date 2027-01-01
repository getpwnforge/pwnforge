// src/hooks/useTabParam.ts
import { useLocation, useNavigate } from "react-router";

/**
 * A choice kept in the query string, `?tab=` unless `name` says otherwise. An
 * unknown value reads as `fallback`, which the address leaves out. A change
 * replaces the entry of the history, and keeps the other parameters and what
 * follows the `#`, which `setSearchParams` would drop.
 */
export function useTabParam<T extends string>(
  tabs: readonly T[],
  fallback: NoInfer<T>,
  name = "tab",
): [tab: T, setTab: (tab: T) => void] {
  const { pathname, search, hash, state } = useLocation() as ReturnType<typeof useLocation> & { state: unknown };
  const navigate = useNavigate();
  const value = new URLSearchParams(search).get(name);

  function setTab(tab: T) {
    const params = new URLSearchParams(search);
    if (tab === fallback) params.delete(name);
    else params.set(name, tab);
    void navigate({ pathname, search: params.toString(), hash }, { replace: true, state });
  }

  return [tabs.find((tab) => tab === value) ?? fallback, setTab];
}
