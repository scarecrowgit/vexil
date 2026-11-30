{{- define "vexil.name" -}}
{{- default .Chart.Name .Values.nameOverride | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "vexil.fullname" -}}
{{- if .Values.fullnameOverride -}}
{{- .Values.fullnameOverride | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- $name := default .Chart.Name .Values.nameOverride -}}
{{- if contains $name .Release.Name -}}
{{- .Release.Name | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- printf "%s-%s" .Release.Name $name | trunc 63 | trimSuffix "-" -}}
{{- end -}}
{{- end -}}
{{- end -}}

{{- define "vexil.chart" -}}
{{- printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "vexil.labels" -}}
helm.sh/chart: {{ include "vexil.chart" . }}
app.kubernetes.io/name: {{ include "vexil.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end -}}

{{- define "vexil.selectorLabels" -}}
app.kubernetes.io/name: {{ include "vexil.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{- define "vexil.image" -}}
{{- printf "%s:%s" .Values.image.repository (default .Chart.AppVersion .Values.image.tag) -}}
{{- end -}}

{{- define "vexil.serviceAccountName" -}}
{{- if .Values.serviceAccount.create -}}
{{- default (include "vexil.fullname" .) .Values.serviceAccount.name -}}
{{- else -}}
{{- default "default" .Values.serviceAccount.name -}}
{{- end -}}
{{- end -}}

{{/* Env vars shared by every Vexil container. */}}
{{- define "vexil.commonEnv" -}}
{{- range $k, $v := .Values.commonEnv }}
- name: {{ $k }}
  value: {{ $v | toString | quote }}
{{- end }}
{{- end -}}

{{/* Env for one component. Args: dict "root" $ "c" <component values> "mode" "runtime|admin" */}}
{{- define "vexil.componentEnv" -}}
{{- $root := .root -}}
{{- $c := .c -}}
- name: VEXIL_MODE
  value: {{ .mode | quote }}
{{- include "vexil.commonEnv" $root }}
{{- if eq .mode "runtime" }}
- name: VEXIL_RUNTIME_DATABASE_URL
  valueFrom:
    secretKeyRef:
      name: {{ $root.Values.database.runtimeUrlSecret.name }}
      key: {{ $root.Values.database.runtimeUrlSecret.key }}
{{- else }}
- name: VEXIL_DATABASE_URL
  valueFrom:
    secretKeyRef:
      name: {{ $root.Values.database.adminUrlSecret.name }}
      key: {{ $root.Values.database.adminUrlSecret.key }}
- name: VEXIL_PUBLIC_ADMIN_URL
  value: {{ $c.publicUrl | quote }}
- name: VEXIL_SECRET_KEY
  valueFrom:
    secretKeyRef:
      name: {{ $root.Values.secretKey.existingSecret }}
      key: {{ $root.Values.secretKey.key }}
{{- if $root.Values.secretKey.previousExistingSecret }}
- name: VEXIL_SECRET_KEY_PREVIOUS
  valueFrom:
    secretKeyRef:
      name: {{ $root.Values.secretKey.previousExistingSecret }}
      key: {{ $root.Values.secretKey.previousKey }}
{{- end }}
{{- end }}
{{- range $k, $v := $c.env }}
- name: {{ $k }}
  value: {{ $v | toString | quote }}
{{- end }}
{{- with $c.extraEnv }}
{{ toYaml . }}
{{- end }}
{{- end -}}
