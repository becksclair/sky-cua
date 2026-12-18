import { resolveSkyConfig } from "./config";
import { createLinuxClient, linuxOwnKeys, type LinuxClient } from "./targets/linux";
import { createMacClient, type MacClient } from "./targets/mac";

export type {
  MacApp,
  MacCaptureInput,
  MacCaptureResult,
  MacClient,
  MacCompactMapInput,
  MacCompactMapResult,
  MacGuidanceClearSessionInput,
  MacGuidanceHandle,
  MacGuidanceOpenInput,
  MacGuidancePendingDecisionInput,
  MacGuidanceRemoveInput,
  MacGuidanceResolveDecisionInput,
  MacGuidanceUpsertInput,
  MacGuidanceWaitInput,
  MacObservation,
  MacOperatorCommandInput,
  MacOperatorPollInput,
  MacOperatorPressInput,
  MacOperatorProposeInput,
  MacOperatorResumeInput,
  MacOperatorSequenceInput,
  MacOperatorSessionHandle,
  MacOperatorSessionOpenInput,
  MacOptions
} from "./targets/mac";
export type {
  CompactContextUpdate,
  CompactPruningMode,
  ControlLayer,
  GuidanceAnchor,
  GuidanceAuthority,
  GuidanceCapabilities,
  GuidanceClearReason,
  GuidanceCoordinateUnit,
  GuidanceMarkGeometry,
  GuidanceMarkInput,
  GuidanceMarkKindTag,
  GuidancePixelTransform,
  GuidancePoint,
  GuidanceRect,
  GuidanceTargetRef,
  GuidanceTone,
  MacAppShot,
  MacCompactMapOptions,
  MacElement,
  MacGuidanceAction,
  MacGuidanceCaptureProtection,
  MacGuidanceHostState,
  MacGuidanceMark,
  MacGuidanceOp,
  MacGuidanceResult,
  MacGuidanceTiming,
  MacSequence,
  MacSequenceEvidence,
  MacSequenceStep,
  MacWindow,
  MacWindowTarget,
  OperatorBasis,
  OperatorCancelReason,
  OperatorCloseReason,
  OperatorCommand,
  OperatorControl,
  OperatorControlMap,
  OperatorEvent,
  OperatorEventKind,
  OperatorPauseReason,
  OperatorPlan,
  OperatorPress,
  OperatorProposeOutcome,
  OperatorProposeStatus,
  OperatorRefusal,
  OperatorRevisionCause,
  OperatorSessionAction,
  OperatorSessionMode,
  OperatorSessionPhase,
  OperatorSessionResult,
  PendingDecisionOutcome
} from "./protocol/generated";
export type { SkyConfig, SkyTarget } from "./config";
export type {
  ActivateWindowInput,
  AppShotCaptureInput,
  ClickInput,
  DragInput,
  LinuxClient,
  LinuxOptions,
  MoveInput,
  PressKeyInput,
  ScrollInput,
  TypeTextInput
} from "./targets/linux";
export type { WindowActionDiagnostic, WindowActionOutcome, WindowTarget } from "./window-action";
export type {
  AppShotAccessibilityStatus,
  AppShotCaptureResult
} from "./protocol/generated";

type SkyClient = LinuxClient | MacClient;

type ResolvedSky = {
  readonly client: SkyClient;
  readonly keys: readonly string[];
};

function propertyValue(resolved: ResolvedSky, property: string): unknown {
  if (!resolved.keys.includes(property)) {
    return undefined;
  }
  return resolved.client[property as keyof SkyClient];
}

function lazySky(): SkyClient {
  const target = {};
  let resolved: ResolvedSky | undefined;
  const resolve = (): ResolvedSky => {
    if (resolved !== undefined) {
      return resolved;
    }
    const config = resolveSkyConfig();
    const client = config.target === "linux" ? createLinuxClient(config) : createMacClient(config);
    resolved = { client, keys: config.target === "linux" ? linuxOwnKeys() : Object.keys(client) };
    return resolved;
  };
  return new Proxy(target, {
    get(_target, property: string | symbol): unknown {
      const state = resolve();
      if (property === "then" || typeof property === "symbol") {
        return undefined;
      }
      return propertyValue(state, property);
    },
    has(_target, property: string | symbol): boolean {
      const state = resolve();
      if (typeof property !== "string") {
        return false;
      }
      return state.keys.includes(property);
    },
    ownKeys(_target): string[] {
      return [...resolve().keys];
    },
    getOwnPropertyDescriptor(_target, property: string | symbol): PropertyDescriptor | undefined {
      const state = resolve();
      if (typeof property !== "string") {
        return undefined;
      }
      if (!state.keys.includes(property)) {
        return undefined;
      }
      return {
        configurable: true,
        enumerable: true,
        writable: false,
        value: propertyValue(state, property)
      };
    },
    getPrototypeOf(): object {
      resolve();
      return Object.prototype;
    }
  }) as SkyClient;
}

// Shared methods were callable with Linux inputs before Darwin was added.
// Preserve those overloads on the unselected root. Both concrete clients
// still validate their own inputs, and platform-only names require narrowing.
type SharedLinuxMethods = Pick<LinuxClient, keyof LinuxClient & keyof MacClient>;
export const sky = lazySky() as SkyClient & SharedLinuxMethods;
