import QtQuick
import QtQuick.Layouts
import Quickshell
import Quickshell.Io
import qs.Commons
import qs.Ui
import "BenchModel.js" as Model

// Widget nativo das bancadas agent-bench v2 para a barra do Omarchy / Station.
// Lê $XDG_RUNTIME_DIR/agent-bench/bar.json (sem dados privados ou URLs).
BarWidget {
  id: root
  moduleName: "lol.benches"

  readonly property string barPath: (Quickshell.env("XDG_RUNTIME_DIR") || "/run/user/1000") + "/agent-bench/bar.json"
  readonly property string cliBin: (Quickshell.env("HOME") || "") + "/.local/bin/agent-bench"
  property var state: null
  property bool panelOpen: false

  function runCli(args) {
    if (action.running) return
    action.command = [root.cliBin].concat(args)
    action.running = true
  }

  FileView {
    id: barFile
    path: root.barPath
    watchChanges: true
    printErrors: false
    onLoaded: root.state = Model.parseBar(text())
    onLoadFailed: root.state = null
    onFileChanged: reload()
  }

  // Releitura leve para cobrir trocas atômicas (rename) caso inotify perca o inode.
  Timer {
    interval: root.benchCount > 0 ? 5000 : 15000
    repeat: true
    running: true
    onTriggered: barFile.reload()
  }

  Process {
    id: action
    onExited: barFile.reload()
  }

  readonly property int benchCount: root.state ? root.state.benchCount : 0
  readonly property int missionCount: root.state ? root.state.missionCount : 0
  readonly property string badgeText: {
    if (!root.state || benchCount === 0) return "▣ 0"
    if (missionCount > 0) return "▣ " + benchCount + "·" + missionCount
    return "▣ " + benchCount
  }
  readonly property color stateDotColor: {
    if (!root.state || benchCount === 0) return Qt.rgba(0.6, 0.65, 0.72, 0.7)
    if (root.state.anyHuman) return "#f59e0b"
    if (root.state.anyPending) return "#ef4444"
    if (root.state.anyCoop) return "#38bdf8"
    return "#22c55e"
  }

  implicitWidth: btn.implicitWidth
  implicitHeight: btn.implicitHeight

  WidgetButton {
    id: btn
    anchors.fill: parent
    bar: root.bar
    text: root.badgeText
    fontSize: Style.font.caption
    horizontalMargin: 6
    dimmed: root.benchCount === 0
    tooltipText: {
      if (!root.state || root.benchCount === 0) {
        var st = root.state && root.state.station ? (" · Station " + root.state.station) : ""
        return "Bancadas dos agentes: nenhuma aberta" + st + "\nClique para abrir painel / ir p/ Station"
      }
      var header = "Bancadas (" + root.benchCount + ") · Missões (" + root.missionCount + ")"
      if (root.state.station) header += " · Super+" + root.state.station
      var lines = [header]
      for (var i = 0; i < root.state.benches.length; i++) {
        var b = root.state.benches[i]
        var mNames = []
        for (var j = 0; j < b.missions.length; j++) mNames.push(b.missions[j].mission)
        var line = b.name + " [" + Model.modeLabel(b.mode) + "] · " + Model.formatIdle(b.idleSeconds)
        if (mNames.length > 0) line += " · " + mNames.join(", ")
        if (b.waiting) line += " · ⏳ " + b.waiting
        if (b.pending) line += " · 📌 " + b.pending.reason
        lines.push(line)
      }
      return lines.join("\n")
    }
    onPressed: function(pressed) {
      if (root.benchCount === 0 && !root.panelOpen) {
        root.runCli(["visit"])
      } else {
        root.panelOpen = !root.panelOpen
      }
    }

    Rectangle {
      anchors.right: parent.right
      anchors.top: parent.top
      anchors.margins: 3
      width: 6
      height: 6
      radius: 3
      color: root.stateDotColor
    }
  }

  component PillAction: Rectangle {
    id: pill
    property string label: ""
    property color tint: Color.bar.active
    signal triggered()
    radius: 5
    implicitWidth: pillText.implicitWidth + 14
    implicitHeight: 24
    color: pillMa.containsMouse ? Qt.rgba(tint.r, tint.g, tint.b, 0.28) : Qt.rgba(tint.r, tint.g, tint.b, 0.14)
    border.color: Qt.rgba(tint.r, tint.g, tint.b, 0.45)
    border.width: 1

    Text {
      id: pillText
      anchors.centerIn: parent
      text: pill.label
      color: Color.bar.text
      font.pixelSize: 11
      font.bold: true
    }

    MouseArea {
      id: pillMa
      anchors.fill: parent
      hoverEnabled: true
      cursorShape: Qt.PointingHandCursor
      onClicked: pill.triggered()
    }
  }

  PopupWindow {
    id: popup
    visible: root.panelOpen
    anchor.item: btn
    anchor.edges: Edges.Bottom | Edges.Right
    implicitWidth: 380
    implicitHeight: Math.min(520, contentCol.implicitHeight + 24)
    color: "transparent"

    Rectangle {
      anchors.fill: parent
      radius: 10
      color: Color.bar.background
      border.color: Color.bar.active
      border.width: 1

      ColumnLayout {
        id: contentCol
        anchors.fill: parent
        anchors.margins: 12
        spacing: 8

        RowLayout {
          Layout.fillWidth: true
          Text {
            text: root.state && root.state.station
              ? "Bancadas · Station " + root.state.station + " (Super+" + root.state.station + ")"
              : "Bancadas dos Agentes"
            color: Color.bar.text
            font.bold: true
            font.pixelSize: 13
            Layout.fillWidth: true
          }
          PillAction {
            label: "Station"
            onTriggered: {
              root.panelOpen = false
              root.runCli(["visit"])
            }
          }
          PillAction {
            label: "✕"
            onTriggered: root.panelOpen = false
          }
        }

        Repeater {
          model: root.state ? root.state.benches : []
          delegate: Rectangle {
            required property var modelData
            Layout.fillWidth: true
            implicitHeight: benchCol.implicitHeight + 14
            radius: 6
            color: Qt.rgba(Color.bar.text.r, Color.bar.text.g, Color.bar.text.b, 0.07)

            ColumnLayout {
              id: benchCol
              anchors.fill: parent
              anchors.margins: 8
              spacing: 5

              RowLayout {
                Layout.fillWidth: true
                Text {
                  text: (modelData.kind === "cofre" ? "🔒 " : (modelData.kind === "persistente" ? "💾 " : "⚡ ")) + modelData.name
                  color: Color.bar.text
                  font.bold: true
                  font.pixelSize: 12
                  Layout.fillWidth: true
                }
                Text {
                  text: Model.modeLabel(modelData.mode) + " · " + Model.formatIdle(modelData.idleSeconds)
                  color: Qt.rgba(Color.bar.text.r, Color.bar.text.g, Color.bar.text.b, 0.7)
                  font.pixelSize: 11
                }
              }

              Text {
                visible: modelData.waiting.length > 0
                text: "⏳ " + modelData.waiting
                color: "#f59e0b"
                font.pixelSize: 11
                wrapMode: Text.WordWrap
                Layout.fillWidth: true
              }

              Text {
                visible: modelData.pending !== null
                text: modelData.pending ? ("📌 " + modelData.pending.mission + ": " + modelData.pending.reason) : ""
                color: "#ef4444"
                font.pixelSize: 11
                wrapMode: Text.WordWrap
                Layout.fillWidth: true
              }

              // Salto em 1 clique direto pra janela da missão específica no Chromium!
              Repeater {
                model: modelData.missions
                delegate: RowLayout {
                  required property var modelData
                  Layout.fillWidth: true
                  Text {
                    text: "  ▸ " + modelData.mission + " (" + modelData.tabs + " aba" + (modelData.tabs === 1 ? "" : "s") + ")"
                    color: Color.bar.active
                    font.pixelSize: 11
                    Layout.fillWidth: true
                  }
                  PillAction {
                    label: "Focar"
                    onTriggered: {
                      root.panelOpen = false
                      root.runCli(["focus-mission", modelData.mission])
                    }
                  }
                }
              }

              RowLayout {
                Layout.fillWidth: true
                spacing: 6
                PillAction {
                  label: "Abrir"
                  onTriggered: { root.panelOpen = false; root.runCli(["visit", modelData.name]) }
                }
                PillAction {
                  label: modelData.mode === "humano" ? "Voltar Coop" : "Pausar"
                  onTriggered: root.runCli(["toggle-control", modelData.name])
                }
                PillAction {
                  label: modelData.peeked ? "Devolver" : "Espiar"
                  onTriggered: { root.panelOpen = false; root.runCli(["peek", modelData.name]) }
                }
              }
            }
          }
        }

        Text {
          visible: !root.state || root.benchCount === 0
          text: "Nenhuma bancada ativa agora."
          color: Qt.rgba(Color.bar.text.r, Color.bar.text.g, Color.bar.text.b, 0.7)
          font.pixelSize: 12
        }
      }
    }
  }
}
