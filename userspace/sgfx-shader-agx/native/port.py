# SPDX-License-Identifier: MIT
"""Bounded source-selection helpers for the standalone Scarlet compiler port."""
def remove_function(text,name):
    marker='\n'+name+'('
    pos=text.index(marker)
    start=text.rfind('\n',0,pos)
    begin=text.index('{',pos)
    depth=1;end=begin+1
    while depth:
        if text[end]=='{':depth+=1
        if text[end]=='}':depth-=1
        end+=1
    return text[:start]+f'\n/* Unused standalone compiler function {name} omitted. */\n'+text[end:]
