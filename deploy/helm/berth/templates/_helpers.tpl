{{- define "berth.fullname" -}}
{{- if contains .Chart.Name .Release.Name }}
{{- .Release.Name | trunc 50 | trimSuffix "-" }}
{{- else }}
{{- printf "%s-%s" .Release.Name .Chart.Name | trunc 50 | trimSuffix "-" }}
{{- end }}
{{- end }}

{{- define "berth.selectorLabels" -}}
app.kubernetes.io/name: {{ .Chart.Name }}
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{- define "berth.labels" -}}
helm.sh/chart: {{ printf "%s-%s" .Chart.Name .Chart.Version | replace "+" "_" | trunc 63 | trimSuffix "-" }}
{{ include "berth.selectorLabels" . }}
app.kubernetes.io/version: {{ .Chart.AppVersion | quote }}
app.kubernetes.io/managed-by: {{ .Release.Service }}
{{- end }}

{{- define "berth.loginClaim" -}}
{{- default (printf "%s-login" (include "berth.fullname" .)) .Values.login.existingClaim }}
{{- end }}

{{- define "berth.appKeyDir" -}}
/etc/berth-github-app
{{- end }}

{{/* Not empty when session tokens come from a GitHub App. */}}
{{- define "berth.usesApp" -}}
{{- with .Values.session.github }}
{{- $app := default dict .app }}
{{- if or $app.clientId $app.existingSecret }}
{{- if .existingSecret }}
{{- fail "set either session.github.existingSecret or session.github.app, not both" }}
{{- end }}
{{- if not (and $app.clientId $app.existingSecret) }}
{{- fail "session.github.app needs both clientId and existingSecret" }}
{{- end }}
{{- "yes" }}
{{- end }}
{{- end }}
{{- end }}

{{/* Not empty when some sessions get a Docker engine. */}}
{{- define "berth.usesDocker" -}}
{{- $docker := default dict .Values.session.docker }}
{{- $uses := $docker.enabled }}
{{- range .Values.rules }}
{{- if .docker }}{{ $uses = true }}{{ end }}
{{- end }}
{{- if $uses }}
{{- if not $docker.image }}
{{- fail "session.docker has no image. With helm upgrade, use --reset-then-reuse-values instead of --reuse-values" }}
{{- end }}
{{- "yes" }}
{{- end }}
{{- end }}

{{- define "berth.config" -}}
allowedRepos: {{ toJson .Values.allowedRepos }}
maxSessions: {{ .Values.maxSessions }}
session:
  {{- with .Values.session }}
  image: {{ printf "%s:%s" .image.repository (default $.Chart.AppVersion .image.tag) | quote }}
  imagePullPolicy: {{ .image.pullPolicy }}
  loginClaim: {{ include "berth.loginClaim" $ }}
  {{- if include "berth.usesApp" $ }}
  githubApp:
    {{- with .github.app }}
    clientId: {{ kindIs "float64" .clientId | ternary (int64 .clientId) .clientId | quote }}
    privateKeyFile: {{ include "berth.appKeyDir" $ }}/private-key.pem
    {{- with .apiUrl }}
    apiUrl: {{ . | quote }}
    {{- end }}
    {{- end }}
  {{- else }}
  githubTokenSecret:
    name: {{ required "session.github.existingSecret or session.github.app is needed" .github.existingSecret }}
    key: {{ .github.key }}
  {{- end }}
  volumeSize: {{ .volume.size }}
  {{- with .volume.storageClass }}
  storageClass: {{ . }}
  {{- end }}
  permissionMode: {{ .permissionMode }}
  {{- with .git.userName }}
  gitUserName: {{ . | quote }}
  {{- end }}
  {{- with .git.userEmail }}
  gitUserEmail: {{ . | quote }}
  {{- end }}
  env: {{ toJson .env }}
  envFromSecrets: {{ toJson .envFromSecrets }}
  nodeSelector: {{ toJson .nodeSelector }}
  resources: {{ toJson .resources }}
  {{- with .skills }}
  {{- if or .plugins .repos .text }}
  skills: {{ toJson . }}
  {{- end }}
  {{- end }}
  {{- with .claudeSettings }}
  claudeSettings: {{ toJson . }}
  {{- end }}
  {{- if include "berth.usesDocker" $ }}
  {{- with .docker }}
  docker:
    enabled: {{ .enabled }}
    image: {{ printf "%s:%s" .image.repository (default $.Chart.AppVersion .image.tag) | quote }}
    imagePullPolicy: {{ .image.pullPolicy }}
    storageSize: {{ .storageSize }}
    resources: {{ toJson .resources }}
  {{- end }}
  {{- end }}
  {{- end }}
rules: {{ toJson .Values.rules }}
{{- end }}
