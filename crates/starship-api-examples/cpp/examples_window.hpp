#pragma once

#include <QByteArray>
#include <QObject>
#include <QString>
#include <QTimer>
#include <QVariantMap>

class ExamplesModel final : public QObject {
    Q_OBJECT
    Q_PROPERTY(QVariantMap snapshot READ snapshot NOTIFY snapshotChanged)
    Q_PROPERTY(QString activePage READ activePage WRITE setActivePage NOTIFY activePageChanged)
    Q_PROPERTY(QString lastError READ lastError NOTIFY lastErrorChanged)

public:
    explicit ExamplesModel(void *ctx, QObject *parent = nullptr);

    QVariantMap snapshot() const { return m_snapshot; }
    QString activePage() const { return m_activePage; }
    void setActivePage(const QString &page);
    QString lastError() const { return m_lastError; }

    Q_INVOKABLE bool dispatch(const QVariantMap &command);
    Q_INVOKABLE void clearError();

public slots:
    void pollSnapshot();

signals:
    void snapshotChanged();
    void activePageChanged();
    void lastErrorChanged();

private:
    void *m_ctx = nullptr;
    QTimer *m_timer = nullptr;
    QByteArray m_lastJson;
    QVariantMap m_snapshot;
    QString m_activePage = QStringLiteral("cluster_widget");
    QString m_lastError;
};
