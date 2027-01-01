import { render, screen } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { beforeEach, expect, it, vi } from "vitest";

import { ErrorBoundary } from "@/components/common/ErrorBoundary";

let broken = true;
function Fragile() {
  if (broken) throw new Error("broken");
  return <p>content</p>;
}

beforeEach(() => {
  broken = true;
  vi.spyOn(console, "error").mockImplementation(() => {});
});

const tree = (resetKey: string) => (
  <>
    <nav>beside</nav>
    <ErrorBoundary resetKey={resetKey} fallback={(retry) => <button onClick={retry}>again</button>}>
      <Fragile />
    </ErrorBoundary>
  </>
);

it("shows the fallback and leaves the rest in place", () => {
  render(tree("a"));
  expect(screen.getByRole("button")).toBeVisible();
  expect(screen.getByText("beside")).toBeVisible();
});

it("shows the children again on demand, and for another key only", async () => {
  const { rerender } = render(tree("a"));
  broken = false;
  rerender(tree("a"));
  expect(screen.queryByText("content")).not.toBeInTheDocument();
  rerender(tree("b"));
  expect(screen.getByText("content")).toBeVisible();

  broken = true;
  rerender(tree("c"));
  broken = false;
  await userEvent.click(screen.getByRole("button"));
  expect(screen.getByText("content")).toBeVisible();
});
