import { invalidArgument } from "../errors";
import type { AppShotCaptureFlags, AppShotCaptureResult, ServiceResponse, WindowActionOutcome } from "../protocol/generated";

export function recordInput(value: unknown, name: string): Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw invalidArgument(`${name} input must be a plain object.`);
  }
  return value as Record<string, unknown>;
}

export function assertKeys(value: Record<string, unknown>, allowed: readonly string[], name: string): void {
  const permitted = new Set(allowed);
  for (const key of Object.keys(value)) {
    if (!permitted.has(key)) {
      throw invalidArgument(`${name} input contains unsupported field ${key}.`);
    }
  }
}

export function finiteNumber(value: unknown, name: string): number {
  if (typeof value !== "number" || !Number.isFinite(value)) {
    throw invalidArgument(`${name} must be a finite number.`);
  }
  return value;
}

export function optionalInteger(
  value: unknown,
  name: string,
  minimum: number,
  maximum: number
): number | undefined {
  if (value === undefined) {
    return undefined;
  }
  if (!Number.isInteger(value) || (value as number) < minimum || (value as number) > maximum) {
    throw invalidArgument(`${name} must be an integer between ${minimum} and ${maximum}.`);
  }
  return value as number;
}

export function windowActionOutcome(value: unknown): WindowActionOutcome {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw invalidArgument("Sky-cua service returned an invalid window action outcome.");
  }
  const outcome = value as Record<string, unknown>;
  if (
    typeof outcome.success !== "boolean" ||
    typeof outcome.message !== "string" ||
    typeof outcome.code !== "string" ||
    !Array.isArray(outcome.diagnostics) ||
    outcome.diagnostics.some((diagnostic) => {
      if (typeof diagnostic !== "object" || diagnostic === null || Array.isArray(diagnostic)) {
        return true;
      }
      const record = diagnostic as Record<string, unknown>;
      return typeof record.code !== "string" ||
        typeof record.message !== "string" ||
        (record.details !== undefined && typeof record.details !== "string");
    })
  ) {
    throw invalidArgument("Sky-cua service returned an invalid window action outcome.");
  }
  return value as WindowActionOutcome;
}

export function captureInput<T>(input: unknown, normalizeTarget: (target: unknown) => T) {
  const value = recordInput(input, "appshot_capture");
  assertKeys(value, ["request_id", "target", "frontmost", "flags"], "appshot_capture");
  if (
    typeof value.request_id !== "string" ||
    !/^(?!\.)[A-Za-z0-9._-]{1,128}$/.test(value.request_id)
  ) {
    throw invalidArgument(
      "request_id must contain 1-128 ASCII letters, digits, '-', '_', or '.', and may not start with '.'."
    );
  }
  const frontmost = value.frontmost === true;
  if (value.frontmost !== undefined && typeof value.frontmost !== "boolean") {
    throw invalidArgument("frontmost must be a boolean when supplied.");
  }
  const target = value.target === undefined
    ? undefined
    : normalizeTarget(value.target);
  if ((target !== undefined) === frontmost) {
    throw invalidArgument(
      "appshot_capture requires exactly one target selector: target or frontmost=true."
    );
  }
  let flags: AppShotCaptureFlags | undefined;
  if (value.flags !== undefined) {
    const flagValues = recordInput(value.flags, "appshot_capture flags");
    assertKeys(flagValues, ["include_ax_text"], "appshot_capture flags");
    if (
      flagValues.include_ax_text !== undefined &&
      typeof flagValues.include_ax_text !== "boolean"
    ) {
      throw invalidArgument("include_ax_text must be a boolean when supplied.");
    }
    flags = {
      ...(flagValues.include_ax_text === undefined
        ? {}
        : { include_ax_text: flagValues.include_ax_text })
    };
  }
  return {
    request_id: value.request_id,
    ...(target === undefined ? {} : { target }),
    ...(frontmost ? { frontmost: true } : {}),
    ...(flags === undefined ? {} : { flags })
  };
}

export function captureResult(response: ServiceResponse, requestId: string): AppShotCaptureResult {
  if (
    response.type !== "appshot_capture" ||
    response.result?.request_id !== requestId ||
    response.result.capture_scope !== "window" ||
    typeof response.result.image?.path !== "string" ||
    response.result.image.path.length === 0 ||
    !(response.result.image.size_bytes > 0) ||
    !(response.result.image.dimensions?.width > 0) ||
    !(response.result.image.dimensions?.height > 0)
  ) {
    throw invalidArgument("Sky-cua service returned an invalid appshot_capture response.");
  }
  return response.result;
}
