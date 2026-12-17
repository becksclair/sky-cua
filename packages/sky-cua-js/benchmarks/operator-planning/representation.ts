import { Buffer } from "node:buffer";
import type {
  CompactContextUpdate,
  MacEffect,
  OperatorBasis,
  OperatorControl,
  OperatorControlMap
} from "../../src/protocol/generated";
import type {
  NormalizationResult,
  RawProviderProposal,
  RepresentationKind
} from "./types";

export type RepresentationSelectionInput = {
  controls: OperatorControlMap | undefined;
  compactUpdate?: CompactContextUpdate;
  /** Optional explicit override for head-to-head benchmark comparisons. */
  forcedRepresentation?: RepresentationKind;
  /** True when the task asks for visual content (e.g., hidden word) or crop is available. */
  hasCropBounds?: boolean;
  /** True on full resync / reconnect recovery when full window grounding is required. */
  requireFullResync?: boolean;
  /** Optional target labels requested by the user/task to verify semantic unambiguity. */
  requestedLabels?: readonly string[];
};

export type RepresentationSelection = {
  kind: RepresentationKind;
  reason: string;
  semanticUsable: boolean;
  estimatedBytes: number;
  estimatedTokens: number;
  imageCount: number;
  ambiguousLabels: string[];
  unlabeledCount: number;
};

const ACTIONABLE_SEMANTIC_ACTIONS = new Set(["press", "click", "pick", "increment", "decrement", "scroll"]);
const VALID_SCROLL_DIRECTIONS = new Set(["up", "down", "left", "right"]);

function isActionableControl(control: OperatorControl): boolean {
  return (
    control.state_flags.includes("enabled") &&
    control.semantic_actions.some(action => ACTIONABLE_SEMANTIC_ACTIONS.has(action))
  );
}

/**
 * Inspects an operator control map for semantic readiness:
 * IDs must be unique, non-empty, current, and actionable without ambiguity.
 */
export function assessControlSemantics(
  controlMap: OperatorControlMap | undefined,
  requestedLabels?: readonly string[]
): {
  usable: boolean;
  reason: string;
  ambiguousLabels: string[];
  unlabeledCount: number;
} {
  if (!controlMap || controlMap.controls.length === 0) {
    return {
      usable: false,
      reason: "no_controls_observed",
      ambiguousLabels: [],
      unlabeledCount: 0
    };
  }

  const seenIndices = new Set<number>();
  const labelCounts = new Map<string, number>();
  let unlabeledCount = 0;
  let actionableCount = 0;

  for (const ctrl of controlMap.controls) {
    if (seenIndices.has(ctrl.element_index)) {
      return {
        usable: false,
        reason: `duplicate_element_index:${ctrl.element_index}`,
        ambiguousLabels: [],
        unlabeledCount
      };
    }
    seenIndices.add(ctrl.element_index);

    const actionable = isActionableControl(ctrl);
    if (actionable) {
      actionableCount += 1;
    }

    const trimmed = ctrl.name?.trim() ?? "";
    if (trimmed.length === 0) {
      if (actionable) {
        unlabeledCount += 1;
      }
      continue;
    }
    labelCounts.set(trimmed, (labelCounts.get(trimmed) ?? 0) + 1);
  }

  const ambiguousLabels = [...labelCounts.entries()]
    .filter(([, count]) => count > 1)
    .map(([label]) => label);

  if (actionableCount === 0) {
    return {
      usable: false,
      reason: "no_actionable_controls",
      ambiguousLabels,
      unlabeledCount
    };
  }

  if (unlabeledCount > 0) {
    return {
      usable: false,
      reason: "missing_labels_on_actionable_controls",
      ambiguousLabels,
      unlabeledCount
    };
  }

  if (ambiguousLabels.length > 0) {
    return {
      usable: false,
      reason: "ambiguous_duplicate_labels",
      ambiguousLabels,
      unlabeledCount
    };
  }

  if (requestedLabels && requestedLabels.length > 0) {
    for (const wanted of requestedLabels) {
      const matched = controlMap.controls.filter(
        c => (c.name?.trim() ?? "").toLowerCase() === wanted.trim().toLowerCase() && isActionableControl(c)
      );
      if (matched.length === 0) {
        return {
          usable: false,
          reason: `requested_label_missing:${wanted}`,
          ambiguousLabels,
          unlabeledCount
        };
      }
      if (matched.length > 1) {
        return {
          usable: false,
          reason: `requested_label_ambiguous:${wanted}`,
          ambiguousLabels: [...ambiguousLabels, wanted],
          unlabeledCount
        };
      }
    }
  }

  return {
    usable: true,
    reason: "unique_current_actionable_ids",
    ambiguousLabels: [],
    unlabeledCount: 0
  };
}

/**
 * Selects the minimum sufficient observation representation:
 * - `subtree_delta` when a revision-scoped compact delta is available and semantically unambiguous
 * - `compact_map` when full control map IDs are unique, current, and actionable
 * - `contextual_crop` when labels are missing or ambiguous and crop bounds exist
 * - `full_image` for full resync or when neither semantics nor crop bounds suffice
 */
export function selectRepresentation(input: RepresentationSelectionInput): RepresentationSelection {
  const semantics = assessControlSemantics(input.controls, input.requestedLabels);
  const compactPayloadBytes = input.controls ? Buffer.byteLength(JSON.stringify(input.controls)) : 0;

  if (input.forcedRepresentation !== undefined) {
    const kind = input.forcedRepresentation;
    return buildSelection(kind, `forced:${kind}`, semantics, compactPayloadBytes);
  }

  if (input.requireFullResync) {
    return buildSelection("full_image", "full_resync_required", semantics, compactPayloadBytes);
  }

  if (semantics.usable) {
    if (input.compactUpdate?.kind === "delta") {
      const deltaBytes = Buffer.byteLength(JSON.stringify(input.compactUpdate));
      return buildSelection("subtree_delta", "revision_scoped_subtree_delta", semantics, deltaBytes);
    }
    return buildSelection("compact_map", semantics.reason, semantics, compactPayloadBytes);
  }

  if (input.hasCropBounds !== false && (semantics.unlabeledCount > 0 || semantics.ambiguousLabels.length > 0)) {
    return buildSelection("contextual_crop", `visual_fallback:${semantics.reason}`, semantics, compactPayloadBytes);
  }

  return buildSelection("full_image", `full_image_fallback:${semantics.reason}`, semantics, compactPayloadBytes);
}

function buildSelection(
  kind: RepresentationKind,
  reason: string,
  semantics: ReturnType<typeof assessControlSemantics>,
  compactBytes: number
): RepresentationSelection {
  switch (kind) {
    case "compact_map": {
      const bytes = Math.max(compactBytes, 420);
      return {
        kind,
        reason,
        semanticUsable: semantics.usable,
        estimatedBytes: bytes,
        estimatedTokens: Math.ceil(bytes / 4),
        imageCount: 0,
        ambiguousLabels: semantics.ambiguousLabels,
        unlabeledCount: semantics.unlabeledCount
      };
    }
    case "subtree_delta": {
      const bytes = Math.max(Math.min(compactBytes, 240), 160);
      return {
        kind,
        reason,
        semanticUsable: semantics.usable,
        estimatedBytes: bytes,
        estimatedTokens: Math.ceil(bytes / 4),
        imageCount: 0,
        ambiguousLabels: semantics.ambiguousLabels,
        unlabeledCount: semantics.unlabeledCount
      };
    }
    case "contextual_crop": {
      // Scoped WebP crop (~18 KB) + minimal anchor metadata
      const bytes = 18_432 + Math.min(compactBytes, 320);
      return {
        kind,
        reason,
        semanticUsable: semantics.usable,
        estimatedBytes: bytes,
        estimatedTokens: 260 + Math.ceil(Math.min(compactBytes, 320) / 4),
        imageCount: 1,
        ambiguousLabels: semantics.ambiguousLabels,
        unlabeledCount: semantics.unlabeledCount
      };
    }
    case "full_image": {
      // Full 1440x900 scoped WebP window capture (~184 KB)
      const bytes = 184_320 + compactBytes;
      return {
        kind,
        reason,
        semanticUsable: semantics.usable,
        estimatedBytes: bytes,
        estimatedTokens: 1_120 + Math.ceil(compactBytes / 4),
        imageCount: 1,
        ambiguousLabels: semantics.ambiguousLabels,
        unlabeledCount: semantics.unlabeledCount
      };
    }
  }
}

/**
 * Normalizes raw ordered computer-use actions from a provider into the local
 * Sky CUA allowlist (`press` or bounded 2..4 step `sequence`), binding each
 * step to an observed actionable control and a checked `MacEffect`.
 *
 * Rejects partial proposals, unobserved branches, disallowed actions,
 * duplicate step IDs, stale/missing bases, and missing effects.
 */
export function normalizeProviderProposal(
  proposal: RawProviderProposal,
  controlMap: OperatorControlMap | undefined,
  currentBasis: OperatorBasis,
  currentSnapshotId: string
): NormalizationResult {
  if (!proposal.complete) {
    return { ok: false, reason: "partial_proposal", detail: "Provider proposal is incomplete; refuse to execute partial plan." };
  }

  if (proposal.unobserved_branch) {
    return {
      ok: false,
      reason: "unobserved_branch",
      detail: "Proposal depends on an unobserved UI branch; must stop and re-observe before continuing."
    };
  }

  if (!proposal.basis || !proposal.snapshot_id) {
    return { ok: false, reason: "missing_basis", detail: "Proposal omitted basis or snapshot_id." };
  }

  if (
    proposal.basis.observation !== currentBasis.observation ||
    proposal.basis.intent !== currentBasis.intent ||
    proposal.basis.control !== currentBasis.control ||
    proposal.snapshot_id !== currentSnapshotId
  ) {
    return {
      ok: false,
      reason: "stale_basis",
      detail: `Proposal basis (${proposal.basis.observation},${proposal.basis.intent},${proposal.basis.control}) does not match live basis (${currentBasis.observation},${currentBasis.intent},${currentBasis.control}).`
    };
  }

  if (proposal.actions.length === 0 || proposal.actions.length > 4) {
    return {
      ok: false,
      reason: "invalid_step_count",
      detail: `Bounded operator plans require 1 to 4 actions; got ${proposal.actions.length}.`
    };
  }

  const controls = controlMap?.controls ?? [];
  const byIndex = new Map<number, OperatorControl>(controls.map(c => [c.element_index, c]));

  // Bounded single-step scroll scoped to an observed scroll-capable control.
  if (proposal.actions.length === 1 && proposal.actions[0]!.type === "scroll") {
    const rawScroll = proposal.actions[0]!;
    const hasScrollArea = controls.some(
      c => c.state_flags.includes("enabled") && c.semantic_actions.includes("scroll")
    );
    if (!hasScrollArea) {
      return {
        ok: false,
        reason: "unactionable_control",
        detail: "No enabled scroll-capable control observed in current window."
      };
    }
    const dir = rawScroll.direction;
    if (typeof dir !== "string" || !VALID_SCROLL_DIRECTIONS.has(dir)) {
      return {
        ok: false,
        reason: "disallowed_action",
        detail: `Invalid scroll direction '${String(dir)}'.`
      };
    }
    const x = rawScroll.x;
    const y = rawScroll.y;
    if (
      typeof x !== "number" ||
      typeof y !== "number" ||
      !Number.isFinite(x) ||
      !Number.isFinite(y) ||
      x < 0 ||
      y < 0
    ) {
      return {
        ok: false,
        reason: "disallowed_action",
        detail: "Scroll coordinates must be non-negative finite pixels inside the observed window."
      };
    }
    return {
      ok: true,
      plan: {
        kind: "scroll",
        basis: { ...proposal.basis },
        snapshot_id: proposal.snapshot_id,
        direction: dir as "up" | "down" | "left" | "right",
        x,
        y
      }
    };
  }

  const seenStepIds = new Set<number>();

  const normalizedSteps: Array<{
    id: number;
    element_index: number;
    effect: MacEffect;
    control_name: string;
  }> = [];

  for (let i = 0; i < proposal.actions.length; i += 1) {
    const raw = proposal.actions[i]!;
    if (raw.type !== "press") {
      return {
        ok: false,
        reason: "disallowed_action",
        detail: `Action '${raw.type}' is outside the operator session press/sequence allowlist.`
      };
    }

    const stepId = raw.step_id ?? i + 1;
    if (!Number.isInteger(stepId) || stepId <= 0) {
      return { ok: false, reason: "invalid_step_count", detail: `Invalid step_id ${String(stepId)}.` };
    }
    if (seenStepIds.has(stepId)) {
      return { ok: false, reason: "duplicate_step_id", detail: `Duplicate step_id ${stepId} in proposal.` };
    }
    seenStepIds.add(stepId);

    let resolved: OperatorControl | undefined;
    if (raw.element_index !== undefined) {
      resolved = byIndex.get(raw.element_index);
    } else if (raw.label !== undefined) {
      const matches = controls.filter(c => (c.name ?? "").toLowerCase() === raw.label!.toLowerCase());
      if (matches.length > 1) {
        return { ok: false, reason: "ambiguous_control", detail: `Label '${raw.label}' matches ${matches.length} controls.` };
      }
      resolved = matches[0];
    }

    if (!resolved) {
      return {
        ok: false,
        reason: "unknown_control",
        detail: `Action step ${stepId} references unobserved control (index=${String(raw.element_index)}, label=${String(raw.label)}).`
      };
    }

    if (!isActionableControl(resolved)) {
      return {
        ok: false,
        reason: "unactionable_control",
        detail: `Control ${resolved.element_index} is disabled or lacks an actionable semantic action.`
      };
    }

    let effect: MacEffect | undefined;
    if (typeof raw.expected_title === "string" && raw.expected_title.trim().length > 0) {
      effect = { kind: "window_title", expected: raw.expected_title };
    } else if (typeof raw.expected_value === "string" && raw.expected_value.length > 0) {
      effect = { kind: "value", element_index: resolved.element_index, expected: raw.expected_value };
    } else if (typeof raw.expected_selected === "boolean") {
      effect = { kind: "selected", element_index: resolved.element_index, expected: raw.expected_selected };
    }

    if (!effect) {
      return {
        ok: false,
        reason: "missing_effect",
        detail: `Step ${stepId} omitted a checked MacEffect predicate.`
      };
    }

    const controlName = resolved.name?.trim() || `control_${resolved.element_index}`;
    normalizedSteps.push({
      id: stepId,
      element_index: resolved.element_index,
      effect,
      control_name: controlName
    });
  }

  if (normalizedSteps.length === 1) {
    const only = normalizedSteps[0]!;
    return {
      ok: true,
      plan: {
        kind: "press",
        basis: { ...proposal.basis },
        snapshot_id: proposal.snapshot_id,
        step: {
          id: only.id,
          element_index: only.element_index,
          effect: only.effect
        },
        control_name: only.control_name
      }
    };
  }

  const reversiblePresses = [...new Set(normalizedSteps.map(s => s.control_name))];
  return {
    ok: true,
    plan: {
      kind: "sequence",
      basis: { ...proposal.basis },
      snapshot_id: proposal.snapshot_id,
      reversible_presses: reversiblePresses,
      steps: normalizedSteps.map(s => ({
        id: s.id,
        element_index: s.element_index,
        effect: s.effect
      }))
    }
  };
}
