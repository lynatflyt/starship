#pragma once

#include <QObject>
#include <QString>

class PlaceholderModel final : public QObject {
    Q_OBJECT
    Q_PROPERTY(QString label READ label CONSTANT)

public:
    explicit PlaceholderModel(QString label, QObject *parent = nullptr);
    QString label() const { return m_label; }

private:
    QString m_label;
};
