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

{{/* Not empty with a main session. Values from before there was one have none. */}}
{{- define "berth.usesMain" -}}
{{- if (default dict .Values.main).enabled }}yes{{ end }}
{{- end }}

{{- define "berth.mainSelectorLabels" -}}
app.kubernetes.io/name: {{ .Chart.Name }}-main
app.kubernetes.io/instance: {{ .Release.Name }}
{{- end }}

{{- define "berth.mainLabels" -}}
{{ omit (include "berth.labels" . | fromYaml) "app.kubernetes.io/name" | toYaml }}
app.kubernetes.io/name: {{ .Chart.Name }}-main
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

{{- define "berth.app" -}}
clientId: {{ kindIs "float64" .app.clientId | ternary (int64 .app.clientId) .app.clientId | quote }}
privateKeyFile: {{ .dir }}/private-key.pem
{{- with .app.apiUrl }}
apiUrl: {{ . | quote }}
{{- end }}
{{- end }}

{{/*
The Apps on other hosts, as JSON: where the key of each is, and in which Secret.
The number is that of the host, since a mountPath can't hold every host.
*/}}
{{- define "berth.hostApps" -}}
{{- $hosts := default dict .Values.session.gitHosts }}
{{- $apps := dict }}
{{- range $i, $name := keys $hosts | sortAlpha }}
{{- $host := default dict (get $hosts $name) }}
{{- $app := default dict $host.app }}
{{- if not (has $host.type (list "github" "gitlab")) }}
{{- fail (printf "session.gitHosts: the type of %s has to be github or gitlab" $name) }}
{{- end }}
{{- if and (eq $host.type "github") (contains ":" (trimSuffix ":443" $name)) }}
{{- fail (printf "session.gitHosts: %s has a port, which works with GitLab only" $name) }}
{{- end }}
{{- if or $app.clientId $app.existingSecret }}
{{- if ne $host.type "github" }}
{{- fail (printf "session.gitHosts: %s has an app, which only GitHub has" $name) }}
{{- end }}
{{- if $host.existingSecret }}
{{- fail (printf "session.gitHosts: set either existingSecret or app for %s, not both" $name) }}
{{- end }}
{{- if not (and $app.clientId $app.existingSecret) }}
{{- fail (printf "session.gitHosts: the app of %s needs both clientId and existingSecret" $name) }}
{{- end }}
{{- $_ := set $apps $name (dict "volume" (printf "git-app-%d" $i) "dir" (printf "/etc/berth-git-apps/%d" $i)
    "secret" $app.existingSecret "key" (default "private-key.pem" $app.key)) }}
{{- end }}
{{- end }}
{{- toJson $apps }}
{{- end }}

{{/* How sessions connect to claude.ai. */}}
{{- define "berth.remoteControl" -}}
{{- $way := default "server" .way }}
{{- if not (has $way (list "server" "single")) }}
{{- fail (printf "%s: remoteControl has to be server or single, not %v" .at .way) }}
{{- end }}
{{- $way }}
{{- end }}

{{/* Which sessions get a Docker engine, unless a rule says otherwise. */}}
{{- define "berth.dockerMode" -}}
{{- $docker := default dict .Values.session.docker }}
{{- $mode := default "never" $docker.mode }}
{{- /* Up to 0.4 there was "enabled". --reuse-values brings it along, without a mode. */}}
{{- if or $docker.enabled (and $docker.mode (not (kindIs "invalid" $docker.enabled))) }}
{{- fail "session.docker.enabled is gone. Leave it out, and set session.docker.mode to always, onRequest or never. With helm upgrade, use --reset-then-reuse-values instead of --reuse-values" }}
{{- end }}
{{- if not (has $mode (list "never" "onRequest" "always")) }}
{{- fail (printf "session.docker.mode has to be never, onRequest or always, not %v" $mode) }}
{{- end }}
{{- $mode }}
{{- end }}

{{/* Not empty when some sessions can get a Docker engine. */}}
{{- define "berth.usesDocker" -}}
{{- $uses := ne (include "berth.dockerMode" .) "never" }}
{{- range .Values.rules }}
{{- if not (kindIs "invalid" .docker) }}
{{- if kindIs "bool" .docker }}
{{- fail (printf "rules: docker: %v is now docker: %s" .docker (ternary "always, or onRequest for sessions that ask for it" "never" .docker)) }}
{{- end }}
{{- if not (has .docker (list "never" "onRequest" "always")) }}
{{- fail (printf "rules: docker has to be never, onRequest or always, not %v" .docker) }}
{{- end }}
{{- if ne .docker "never" }}{{ $uses = true }}{{ end }}
{{- end }}
{{- end }}
{{- if $uses }}
{{- if not (default dict .Values.session.docker).image }}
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
    {{- include "berth.app" (dict "app" .github.app "dir" (include "berth.appKeyDir" $)) | nindent 4 }}
  {{- else }}
  {{- $github := default dict .github }}
  {{- if or $github.existingSecret (not .gitHosts) }}
  githubTokenSecret:
    name: {{ required "session.github.existingSecret, session.github.app or session.gitHosts is needed" $github.existingSecret }}
    key: {{ $github.key }}
  {{- end }}
  {{- end }}
  volumeSize: {{ .volume.size }}
  {{- with .volume.storageClass }}
  storageClass: {{ . }}
  {{- end }}
  permissionMode: {{ .permissionMode }}
  {{- if ne (include "berth.remoteControl" (dict "at" "session" "way" .remoteControl)) "server" }}
  remoteControl: {{ .remoteControl }}
  {{- end }}
  {{- range $.Values.rules }}
  {{- $_ := include "berth.remoteControl" (dict "at" "rules" "way" .remoteControl) }}
  {{- end }}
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
    mode: {{ include "berth.dockerMode" $ }}
    image: {{ printf "%s:%s" .image.repository (default $.Chart.AppVersion .image.tag) | quote }}
    imagePullPolicy: {{ .image.pullPolicy }}
    storageSize: {{ .storageSize }}
    resources: {{ toJson .resources }}
  {{- end }}
  {{- end }}
  {{- end }}
{{- with .Values.session.gitHosts }}
{{- $apps := include "berth.hostApps" $ | fromJson }}
gitHosts:
  {{- range $name, $host := . }}
  {{ $name | quote }}:
    type: {{ $host.type }}
    {{- with $host.existingSecret }}
    tokenSecret: { name: {{ . | quote }}, key: {{ default "token" $host.key | quote }} }
    {{- end }}
    {{- with get $apps $name }}
    app:
      {{- include "berth.app" (dict "app" $host.app "dir" .dir) | nindent 6 }}
    {{- end }}
  {{- end }}
{{- end }}
rules: {{ toJson .Values.rules }}
{{- end }}

{{/* Where sessions can go: DNS, the internet, and what the values add. */}}
{{- define "berth.egress" -}}
- to:
    - namespaceSelector:
        matchLabels:
          kubernetes.io/metadata.name: kube-system
      podSelector:
        matchLabels:
          k8s-app: kube-dns
  ports:
    - { protocol: UDP, port: 53 }
    - { protocol: TCP, port: 53 }
- to:
    - ipBlock:
        cidr: 0.0.0.0/0
        except: {{- toYaml .Values.networkPolicy.blockedCidrs | nindent 10 }}
    - ipBlock:
        cidr: ::/0
        except: {{- toYaml .Values.networkPolicy.blockedCidrsV6 | nindent 10 }}
{{- with .Values.networkPolicy.extraEgress }}
{{- toYaml . | nindent 0 }}
{{- end }}
{{- end }}
