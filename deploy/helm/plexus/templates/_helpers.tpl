{{- define "plexus.labels" -}}
app.kubernetes.io/name: plexus-agent
app.kubernetes.io/instance: {{ .Release.Name }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/part-of: plexus
{{- end }}

{{- define "plexus.selector" -}}
app.kubernetes.io/name: plexus-agent
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{- define "plexus.image" -}}
{{- if .Values.image.digest -}}
{{ .Values.image.repository }}@{{ .Values.image.digest }}
{{- else -}}
{{ .Values.image.repository }}:{{ .Values.image.tag | default .Chart.AppVersion }}
{{- end -}}
{{- end }}
