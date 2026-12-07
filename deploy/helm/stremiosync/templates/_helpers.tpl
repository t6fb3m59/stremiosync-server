{{- define "stremiosync.name" -}}
{{- .Chart.Name | trunc 63 | trimSuffix "-" -}}
{{- end -}}

{{- define "stremiosync.fullname" -}}
{{- if contains .Chart.Name .Release.Name -}}
{{- .Release.Name | trunc 63 | trimSuffix "-" -}}
{{- else -}}
{{- printf "%s-%s" .Release.Name .Chart.Name | trunc 63 | trimSuffix "-" -}}
{{- end -}}
{{- end -}}

{{- define "stremiosync.selectorLabels" -}}
app.kubernetes.io/name: {{ include "stremiosync.name" . }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end -}}

{{- define "stremiosync.labels" -}}
{{ include "stremiosync.selectorLabels" . }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version }}
{{- end -}}

{{- define "stremiosync.passwordSecret" -}}
{{- if .Values.password.existingSecret -}}
{{- .Values.password.existingSecret -}}
{{- else -}}
{{- include "stremiosync.fullname" . -}}
{{- end -}}
{{- end -}}
