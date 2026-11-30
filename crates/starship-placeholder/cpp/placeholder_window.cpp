#include "placeholder_window.hpp"
#include "placeholder_bridge.h"

#include <QByteArray>
#include <QGuiApplication>
#include <QQmlApplicationEngine>
#include <QQmlContext>
#include <QUrl>

PlaceholderModel::PlaceholderModel(QString label, QObject *parent)
    : QObject(parent), m_label(std::move(label)) {}

static const char kPlaceholderQml[] = R"QML(
import QtQuick

Window {
    visible: true
    width: 480
    height: 120
    title: placeholderModel.label
    flags: Qt.Window | Qt.FramelessWindowHint
    color: "#202a35"

    Text {
        anchors.fill: parent
        anchors.margins: 12
        text: placeholderModel.label
        color: "#e7edf4"
        horizontalAlignment: Text.AlignHCenter
        verticalAlignment: Text.AlignVCenter
        font.pixelSize: 24
        elide: Text.ElideRight
    }
}
)QML";

extern "C" int placeholder_run_qt(int argc, char **argv, const char *label) {
    QGuiApplication app(argc, argv);
    PlaceholderModel model(QString::fromUtf8(label ? label : ""));

    QQmlApplicationEngine engine;
    engine.rootContext()->setContextProperty(QStringLiteral("placeholderModel"), &model);
    engine.loadData(
        QByteArray(kPlaceholderQml, static_cast<qsizetype>(sizeof(kPlaceholderQml) - 1)),
        QUrl(QStringLiteral("qrc:/starship/placeholder.qml"))
    );
    if (engine.rootObjects().isEmpty()) {
        return 1;
    }
    return app.exec();
}
