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

{{/* BGP peers as the agent reads them: ASN@ADDRESS[:PORT], comma-separated. */}}
{{- define "plexus.bgpPeers" -}}
{{- range $i, $p := .Values.bgp.peers -}}
{{- if $i }},{{ end }}{{ int64 $p.asn }}@{{ $p.address }}{{ with $p.port }}:{{ int . }}{{ end }}
{{- range $key, $value := $p.nodeSelector }};{{ $key }}={{ $value }}{{ end }}
{{- end -}}
{{- end -}}
