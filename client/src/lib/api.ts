import {
  type AirconDevice,
  type Attention,
  errorMessage,
  type LabelTraits,
  type MeterView,
  type AdapterView,
  type Outage,
  type Outdoor,
  type Place,
  type SceneRun,
  type SetupCodeKind,
  type Switch,
  type SwitchEntry,
  type WatchLight,
} from "./admin";

export interface Watch {
  checked_at: number | null;
  server_reachable: boolean | null;
  server_since: number | null;
  server_outage: Outage | null;
  wifi_all_down: boolean;
  lights: WatchLight[];
}

export interface LabelRef {
  id: number;
  name: string;
}

export interface Device {
  id: number;
  name: string;
  vendor: string | null;
  product_name: string | null;
  state: "unconnected" | "connected" | "no_response" | null;
  kind: "light" | "plug" | "aircon" | "sensor" | "other" | null;
  /** A plug's On/Off; whether a sensor drives the air conditioner under its labels. */
  on: boolean | null;
  /** What a sensor last measured. */
  climate: Climate | null;
  /** The modes it offers, such as an air conditioner's IR protocols, and the one it is in. */
  modes: Modes | null;
  wifi_ssid: string | null;
  network: "wifi" | "thread" | "ethernet" | null;
  labels: LabelRef[];
  ignored: boolean;
  /** Once connected and served no more: it left the fabric. `null` when unknown. */
  left_fabric?: boolean | null;
  left_at?: number | null;
  /** Kind of the stored Matter setup code: `"qr"`, `"manual"`, or `null` when none is saved. */
  setup_code_kind?: SetupCodeKind | null;
}

export interface Modes {
  current: number | null;
  options: { mode: number; label: string }[];
}

export interface Climate {
  temperature: number | null;
  humidity: number | null;
  battery: number | null;
}

export interface Pc {
  name: string;
  /** `null` while the PC does not say. */
  sleeping: boolean | null;
}

export interface Label extends LabelTraits {
  id: number;
  name: string;
  on: boolean | null;
  schedule: Switch[];
  device_count: number;
}

export interface Meter extends MeterView, AdapterView {
  /** As the user named it; `null` until then. */
  name: string | null;
  /** The labels whose air conditioners it drives while `on`. */
  labels: { id: number; name: string }[];
  on: boolean;
  powered_on_at: number | null;
  power_cycled_at: number | null;
  reading: {
    temperature: number;
    humidity: number;
    co2: number;
    battery: number;
  } | null;
}

export interface Aircon {
  aircons: AirconUnit[];
  outdoor: Outdoor | null;
  location: Place;
}

export interface AirconRule {
  cool_above: number | null;
  cool_to: number | null;
  stop_below: number | null;
  heat_below: number | null;
  heat_to: number | null;
  heat_until: number | null;
}

export interface AirconUnit extends AirconDevice {
  id: number;
  name: string;
  /** The active automation rule from the YAML config, or `null` when disabled. */
  rule?: AirconRule | null;
  /** The sensor driving it: on, under one of its labels; the SwitchBot meter has no id. */
  sensor: { id: number | null; name: string } | null;
  reading: Pick<Climate, "temperature" | "humidity"> | null;
  /** Why its latest run did what it did. */
  reason: string | null;
}

export interface Location extends Place {
  address: string | null;
  /** The home itself, as a phone standing in it measured; what `near` measures from. */
  pin: { latitude: number; longitude: number } | null;
}

export interface Scene {
  name: string;
  /** Each step as it is written, on a line. */
  steps: string[];
}

export interface Scenes {
  /** The document as written, comments and all. */
  yaml: string;
  scenes: Scene[];
}

export interface Phone {
  id: string;
  name: string;
  registered_at: number;
}

export class ApiError extends Error {
  constructor(
    message: string,
    readonly status: number,
  ) {
    super(message);
  }
}

async function request<T>(
  method: string,
  url: string,
  body?: unknown,
  signal?: AbortSignal,
): Promise<T> {
  const response = await fetch(url, {
    method,
    signal,
    headers:
      body === undefined ? undefined : { "content-type": "application/json" },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const text = await response.text();
  const json: unknown = text ? JSON.parse(text) : null;
  if (!response.ok) {
    throw new ApiError(errorMessage(response.status, json), response.status);
  }
  return json as T;
}

export const api = {
  devices: (signal?: AbortSignal) =>
    request<Device[]>("GET", "/api/devices", undefined, signal),
  device: (id: string, signal?: AbortSignal) =>
    request<Device>(
      "GET",
      `/api/devices/${encodeURIComponent(id)}`,
      undefined,
      signal,
    ),
  updateDevice: (
    id: number,
    patch: Partial<{
      name: string;
      label_ids: number[];
      ignored: boolean;
      qr_payload: string;
      manual_code: string;
    }>,
  ) => request<Device>("PATCH", `/api/devices/${id}`, patch),
  reconnectDevice: (id: number) =>
    request<{ device: Device }>("POST", `/api/devices/${id}/reconnect`),
  deleteDevice: (id: number) => request<null>("DELETE", `/api/devices/${id}`),
  removeLightNode: (node: number) =>
    request<null>("DELETE", `/api/lights/nodes/${node}`),
  switchDevice: (id: number, on: boolean) =>
    request<{ state: string }>(
      "POST",
      `/api/devices/${id}/${on ? "on" : "off"}`,
    ),
  changeMode: (id: number, mode: number) =>
    request<{ mode: number }>("POST", `/api/devices/${id}/mode`, { mode }),
  labels: (signal?: AbortSignal) =>
    request<Label[]>("GET", "/api/labels", undefined, signal),
  createLabel: (name: string) =>
    request<Label>("POST", "/api/labels", { name }),
  updateLabel: (id: number, patch: Partial<LabelTraits & { name: string }>) =>
    request<Label>("PATCH", `/api/labels/${id}`, patch),
  deleteLabel: (id: number) => request<null>("DELETE", `/api/labels/${id}`),
  meter: (signal?: AbortSignal) =>
    request<Meter>("GET", "/api/meter", undefined, signal),
  updateMeter: (
    patch: Partial<{ name: string | null; labels: number[]; on: boolean }>,
  ) => request<Meter>("PUT", "/api/meter", patch),
  aircon: (signal?: AbortSignal) =>
    request<Aircon>("GET", "/api/aircon", undefined, signal),
  location: (signal?: AbortSignal) =>
    request<Location>("GET", "/api/location", undefined, signal),
  updateLocation: (address: string) =>
    request<Location>("PUT", "/api/location", { address }),
  clearPin: () => request<Location>("PUT", "/api/location", { pin: null }),
  scenes: (signal?: AbortSignal) =>
    request<Scenes>("GET", "/api/scenes", undefined, signal),
  runScene: (name: string) =>
    request<SceneRun>("POST", `/api/scenes/${encodeURIComponent(name)}/run`),
  phones: (signal?: AbortSignal) =>
    request<Phone[]>("GET", "/api/phones", undefined, signal),
  deletePhone: (id: string) =>
    request<null>("DELETE", `/api/phones/${encodeURIComponent(id)}`),
  // `from` is the state the button pressed read as, so that a page read before the label last
  // changed still does what it reads; null leaves the way to home-link.
  toggleLabel: (id: number, from: boolean | null) =>
    request<{
      on: boolean | null;
      no_response: number;
      failed: number;
      missing: number;
      devices: SwitchEntry[];
      missing_devices: { id: number; name: string }[];
    }>(
      "POST",
      `/api/labels/${id}/toggle`,
      from === null ? undefined : { from },
    ),
  pcs: (signal?: AbortSignal) =>
    request<Pc[]>("GET", "/api/pcs", undefined, signal),
  sleepPc: (name: string, sleep: boolean) =>
    request<{ status: string; sleeping: boolean | null }>(
      "POST",
      `/api/pcs/${encodeURIComponent(name)}/${sleep ? "sleep" : "wake"}`,
    ),
  watch: (signal?: AbortSignal) =>
    request<Watch>("GET", "/api/lights/watch", undefined, signal),
  attention: (signal?: AbortSignal) =>
    request<{ items: Attention[] }>("GET", "/api/attention", undefined, signal),
  outages: (signal?: AbortSignal) =>
    request<{ outages: Outage[] }>(
      "GET",
      "/api/lights/outages",
      undefined,
      signal,
    ),
};

export const aborted = (error: unknown) =>
  error instanceof DOMException && error.name === "AbortError";

export const missing = (error: unknown) =>
  error instanceof ApiError && error.status === 404;
