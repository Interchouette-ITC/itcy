// Copyright (c) 2026 Interchouette-ITC
// SPDX-License-Identifier: BUSL-1.1

export function digestSearchLimit(mode, query) {
  const positive = query
    .split(/\s+/)
    .filter((term) => !term.startsWith("-"))
    .join(" ")
    .toLowerCase();
  return mode === "digest" && (positive.includes("rust") || positive.includes("ratatui"))
    ? 10
    : 3;
}
