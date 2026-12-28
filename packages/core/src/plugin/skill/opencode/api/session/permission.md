# session/permission

## GET /api/session/{sessionID}/permission

Retrieve pending permission requests owned by a session.

Returns: `{ data: Permission.Request[] }`

## GET /api/session/{sessionID}/permission/{requestID}

Retrieve a pending permission request owned by a session.

Returns: `{ data: Permission.Request }`

## Types

- `Form.BooleanField`: `{ key: string; title?: string; description?: string; required?: boolean; hidden?: boolean; readOnly?: boolean; when?: Form.When[]; type: "boolean"; default?: boolean }`
- `Form.ExternalField`: `{ key: string; type: "external"; url: string; title?: string; description?: string }`
- `Form.Field`: `Form.StringField | Form.NumberField | Form.IntegerField | Form.BooleanField | Form.MultiselectField | Form.ExternalField | Form.TableField`
- `Form.Fields`: `Form.Field[]`
- `Form.IntegerField`: `{ key: string; title?: string; description?: string; required?: boolean; hidden?: boolean; readOnly?: boolean; when?: Form.When[]; type: "integer"; minimum?: number; maximum?: number; default?: number }`
- `Form.MultiselectField`: `{ key, title, description, required, hidden, readOnly, when, type, options, minItems, maxItems, custom, default }`
- `Form.NumberField`: `{ key: string; title?: string; description?: string; required?: boolean; hidden?: boolean; readOnly?: boolean; when?: Form.When[]; type: "number"; minimum?: number; maximum?: number; default?: number }`
- `Form.StringField`: `{ key, title, description, required, hidden, readOnly, when, type, format, minLength, maxLength, pattern, placeholder, default, options, custom }`
- `Form.TableCellValue`: `string | number | boolean`
- `Form.TableColumn`: `Form.StringField | Form.NumberField | Form.IntegerField | Form.BooleanField`
- `Form.TableField`: `{ key: string; title?: string; description?: string; required?: boolean; hidden?: boolean; readOnly?: boolean; when?: Form.When[]; type: "table"; columns: Form.TableColumn[]; rows: Form.TableRow[]; removable?: boolean }`
- `Form.TableRow`: `{ id: string; cells: Record<string, Form.TableCellValue> }`
- `Form.When`: `{ key: string; op: "eq" | "neq"; value: string | number | boolean }`
- `Permission.Edit`: `{ fields: Form.Fields }`
- `Permission.Request`: `{ id: string; sessionID: string; action: string; resources: string[]; save?: string[]; metadata?: Record<string, unknown>; source?: Permission.Source; message?: string; experimental?: Permission.RequestExperimental }`
- `Permission.RequestExperimental`: `{ edit?: Permission.Edit }`
- `Permission.Source`: `{ type: "tool"; messageID: string; id: string }`
