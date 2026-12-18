import type { CacheStrategyCatalog, RouteConfig, RouteEffective } from "@/types/routes";
import { api } from "./http";
export async function getRoutes(): Promise<RouteConfig[]> {
  return (await api.get("/routes")).data;
}
export interface RouteSnapshot {
  routes: RouteConfig[];
  etag?: string;
}

export async function getRouteSnapshot(): Promise<RouteSnapshot> {
  const { data, headers } = await api.get<RouteConfig[]>("/routes");
  return { routes: data, etag: headers.etag };
}

export async function updateRoutes({ routes, etag }: RouteSnapshot): Promise<RouteSnapshot> {
  const response = await api.put<RouteConfig[]>("/routes", routes, {
    headers: etag ? { "If-Match": etag } : undefined,
  });
  return { routes: response.data, etag: response.headers.etag };
}
export async function getRouteEffective(id: number): Promise<RouteEffective> {
  return (await api.get("/routes/effective", { params: { id } })).data;
}
export async function getCacheStrategyCatalog(): Promise<CacheStrategyCatalog> {
  return (await api.get("/cache-strategies/catalog")).data;
}
