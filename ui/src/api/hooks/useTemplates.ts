import { useIdentity } from './useIdentity'
import { useQuery, useMutation, useQueryClient } from '@tanstack/react-query'
import { apiGet, apiPost, apiPut, apiDelete, encodePathSegment } from '../client'
import type {
  Template,
  TemplateProfile,
  TemplateListResponse,
  TemplateProfileListResponse,
  CreateTemplateRequest,
  UpdateTemplateRequest,
  CreateTemplateResponse,
  CreateProfileRequest,
  UpdateProfileRequest,
  CreateProfileResponse,
  RenderPreviewRequest,
  RenderPreviewResponse,
} from '../../types'

// ---- Templates ----

export function useTemplates(cursor?: string, pageIndex = 0) {
  const { data: identity } = useIdentity()
  return useQuery({
    queryKey: ['templates', identity, 'list', cursor, pageIndex],
    queryFn: () => apiGet<TemplateListResponse>('/v1/templates', { limit: 100, cursor }),
    enabled: !!identity,
    staleTime: 0,
    refetchInterval: 30000,
  })
}

export function useTemplate(id: string | undefined) {
  const { data: identity } = useIdentity()
  return useQuery({
    queryKey: ['templates', identity, 'detail', id],
    queryFn: () => apiGet<Template>(`/v1/templates/${encodePathSegment(id!)}`),
    enabled: !!id && !!identity,
  })
}

export function useCreateTemplate() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (request: CreateTemplateRequest) =>
      apiPost<CreateTemplateResponse>('/v1/templates', request),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['templates'] }),
  })
}

export function useUpdateTemplate() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: ({ id, body }: { id: string; body: UpdateTemplateRequest }) =>
      apiPut<Template>(`/v1/templates/${encodePathSegment(id)}`, body),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['templates'] }),
  })
}

export function useDeleteTemplate() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (id: string) => apiDelete(`/v1/templates/${encodePathSegment(id)}`),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['templates'] }),
  })
}

// ---- Profiles ----

export function useTemplateProfiles(cursor?: string, pageIndex = 0) {
  const { data: identity } = useIdentity()
  return useQuery({
    queryKey: ['template-profiles', identity, 'list', cursor, pageIndex],
    queryFn: () => apiGet<TemplateProfileListResponse>('/v1/templates/profiles', { limit: 100, cursor }),
    enabled: !!identity,
    staleTime: 0,
    refetchInterval: 30000,
  })
}

export function useTemplateProfile(id: string | undefined) {
  const { data: identity } = useIdentity()
  return useQuery({
    queryKey: ['template-profiles', identity, 'detail', id],
    queryFn: () => apiGet<TemplateProfile>(`/v1/templates/profiles/${encodePathSegment(id!)}`),
    enabled: !!id && !!identity,
  })
}

export function useCreateProfile() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (request: CreateProfileRequest) =>
      apiPost<CreateProfileResponse>('/v1/templates/profiles', request),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['template-profiles'] }),
  })
}

export function useUpdateProfile() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: ({ id, body }: { id: string; body: UpdateProfileRequest }) =>
      apiPut<TemplateProfile>(`/v1/templates/profiles/${encodePathSegment(id)}`, body),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['template-profiles'] }),
  })
}

export function useDeleteProfile() {
  const qc = useQueryClient()
  return useMutation({
    mutationFn: (id: string) => apiDelete(`/v1/templates/profiles/${encodePathSegment(id)}`),
    onSuccess: () => void qc.invalidateQueries({ queryKey: ['template-profiles'] }),
  })
}

// ---- Render Preview ----

export function useRenderPreview() {
  return useMutation({
    mutationFn: (request: RenderPreviewRequest) =>
      apiPost<RenderPreviewResponse>('/v1/templates/render', request),
  })
}
