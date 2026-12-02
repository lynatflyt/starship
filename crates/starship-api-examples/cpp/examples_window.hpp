#pragma once

#include <QByteArray>
#include <QObject>
#include <QString>
#include <QTimer>
#include <QVariantMap>

#include <memory>

class ExamplesModel final : public QObject {
    Q_OBJECT
    Q_PROPERTY(QVariantMap snapshot READ snapshot NOTIFY snapshotChanged)
    Q_PROPERTY(QString activePage READ activePage WRITE setActivePage NOTIFY activePageChanged)
    Q_PROPERTY(QString lastError READ lastError NOTIFY lastErrorChanged)
    Q_PROPERTY(QString qmlError READ qmlError NOTIFY qmlErrorChanged)

public:
    struct DispatchShared;

    explicit ExamplesModel(void *ctx, QObject *parent = nullptr);
    ~ExamplesModel() override;

    QVariantMap snapshot() const { return m_snapshot; }
    QString activePage() const { return m_activePage; }
    void setActivePage(const QString &page);
    QString lastError() const { return m_lastError; }
    QString qmlError() const { return m_qmlError; }
    void setQmlError(const QString &err);

    Q_INVOKABLE bool dispatch(const QVariantMap &command);
    Q_INVOKABLE void clearError();

public slots:
    void pollSnapshot();

signals:
    void snapshotChanged();
    void activePageChanged();
    void lastErrorChanged();
    void qmlErrorChanged();

private:
    void finishDispatch(bool ok, const QString &errText);

    void *m_ctx = nullptr;
    std::shared_ptr<DispatchShared> m_dispatch;
    QTimer *m_timer = nullptr;
    QByteArray m_lastJson;
    QVariantMap m_snapshot;
    QString m_activePage = QStringLiteral("cluster_widget");
    QString m_lastError;
    QString m_qmlError;
};
