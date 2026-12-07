import { readFileSync, readdirSync } from 'node:fs';
import { createRequire } from 'node:module';
import { sourceRepo } from './source-defaults.mjs';
const ts=createRequire(import.meta.url)(`${sourceRepo}/ui/node_modules/typescript`);
const interfaces=new Map(),aliases=new Map();
const dtoFiles=[...readdirSync(`${sourceRepo}/ui/src/types`).filter(f=>f.endsWith('.ts')).map(f=>`ui/src/types/${f}`),'ui/src/api/config-package.ts','ui/src/api/config-transfer.ts'];
for(const file of dtoFiles) {
 const ast=ts.createSourceFile(file,readFileSync(`${sourceRepo}/${file}`,'utf8'),ts.ScriptTarget.Latest,true);
 for(const statement of ast.statements) {
  if(ts.isInterfaceDeclaration(statement))interfaces.set(statement.name.text,statement);
  if(ts.isTypeAliasDeclaration(statement))aliases.set(statement.name.text,statement.type);
 }
}
const nameOf=(type)=>type.getText().split('.').at(-1);
export function validateDto(name,value) {
 const issues=[];
 function check(type,v,path,seen=new Set()) {
  if(ts.isArrayTypeNode(type)){if(!Array.isArray(v)){issues.push(`${path}: expected array`);return;}v.forEach((x,i)=>check(type.elementType,x,`${path}[${i}]`,seen));return;}
  if(ts.isUnionTypeNode(type)){const before=issues.length;let options=[];for(const item of type.types){issues.splice(before);check(item,v,path,seen);if(issues.length===before)return;options.push(...issues.slice(before));}issues.splice(before);issues.push(`${path}: no union alternative matched (${options.slice(0,3).join(', ')})`);return;}
  if(ts.isLiteralTypeNode(type)){const expected=type.literal.kind===ts.SyntaxKind.NullKeyword?null:type.literal.kind===ts.SyntaxKind.TrueKeyword?true:type.literal.kind===ts.SyntaxKind.FalseKeyword?false:ts.isNumericLiteral(type.literal)?Number(type.literal.text):type.literal.text;if(v!==expected)issues.push(`${path}: expected literal ${expected}`);return;}
  if(ts.isTypeLiteralNode(type)){members(type.members,v,path,seen);return;}
  if(ts.isTypeReferenceNode(type)){const name=nameOf(type.typeName);if(name==='Array'){check(ts.factory.createArrayTypeNode(type.typeArguments[0]),v,path,seen);return;}if(name==='Record'){if(!v||typeof v!=='object'||Array.isArray(v)){issues.push(`${path}: expected record`);return;}if(type.typeArguments?.[1])Object.entries(v).forEach(([k,x])=>check(type.typeArguments[1],x,`${path}.${k}`,seen));return;}if(name==='Partial'||name==='Pick'||name==='Omit')return;if(interfaces.has(name)){object(name,v,path,seen);return;}if(aliases.has(name)){check(aliases.get(name),v,path,seen);return;}return;}
  const primitives={ [ts.SyntaxKind.StringKeyword]:'string',[ts.SyntaxKind.NumberKeyword]:'number',[ts.SyntaxKind.BooleanKeyword]:'boolean' };
  const expected=primitives[type.kind];if(expected&&(typeof v!==expected||(expected==='number'&&!Number.isFinite(v))))issues.push(`${path}: expected ${expected}`);
 }
 function members(fields,v,path,seen){if(!v||typeof v!=='object'||Array.isArray(v)){issues.push(`${path}: expected object`);return;}for(const field of fields){if(!ts.isPropertySignature(field)||!field.type)continue;const name=field.name.getText().replace(/^['"]|['"]$/g,'');if(!(name in v)||v[name]===undefined){if(!field.questionToken)issues.push(`${path}.${name}: missing required field`);continue;}check(field.type,v[name],`${path}.${name}`,seen);}}
 function object(name,v,path,seen){if(seen.has(name))return;const next=new Set(seen).add(name),node=interfaces.get(name);for(const clause of node.heritageClauses||[])for(const base of clause.types)if(interfaces.has(base.expression.getText()))object(base.expression.getText(),v,path,next);members(node.members,v,path,next);}
 if(!interfaces.has(name))throw new Error(`Unknown DTO ${name}`);object(name,value,name,new Set());return issues;
}
