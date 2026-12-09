// SPDX-License-Identifier: MIT
// Explicit cold validation only. Never called by normal Draw or compilation.
#if defined(__aarch64__)
#include <pthread.h>
#include <sched.h>
#include <stdatomic.h>
#include <stdint.h>
#include "platform/compat.h"
static _Thread_local uint64_t tls_value;
static pthread_key_t check_key;
static atomic_uint ready,destructors,failed,abandon;
struct check_context { uint64_t expected; uint64_t *main_address; };
static void cleanup(void *value) { if(value)atomic_fetch_add(&destructors,1); }
static void *check_thread(void *opaque) {
 struct check_context *ctx=opaque;
 tls_value=ctx->expected;
 if(&tls_value==ctx->main_address || pthread_setspecific(check_key,ctx)!=0)
  atomic_store(&failed,1);
 atomic_fetch_add(&ready,1);
 while(atomic_load(&ready)<2 && !atomic_load(&abandon))sched_yield();
 if(tls_value!=ctx->expected)atomic_store(&failed,1);
 return NULL;
}
int scarlet_agx_runtime_check(void);
int scarlet_agx_runtime_check(void) {
 uint64_t original_control,original_status,actual_control,actual_status;
 __asm__ volatile("mrs %0, fpcr":"=r"(original_control));
 __asm__ volatile("mrs %0, fpsr":"=r"(original_status));
 uint64_t control=(original_control & ~UINT64_C(0xc09f00))|UINT64_C(0x800000);
 uint64_t status=original_status|UINT64_C(0x95);
 __asm__ volatile("msr fpcr, %0"::"r"(control):"memory");
 __asm__ volatile("msr fpsr, %0"::"r"(status):"memory");
 struct scarlet_agx_fenv env;
 scarlet_agx_feholdexcept(&env);
 __asm__ volatile("mrs %0, fpcr":"=r"(actual_control));
 __asm__ volatile("mrs %0, fpsr":"=r"(actual_status));
 int error=(actual_control!=(control & ~UINT64_C(0x9f00)) ||
            actual_status!=(status & ~UINT64_C(0x9f)));
 scarlet_agx_fesetenv(&env);
 __asm__ volatile("mrs %0, fpcr":"=r"(actual_control));
 __asm__ volatile("mrs %0, fpsr":"=r"(actual_status));
 error|=(actual_control!=control || actual_status!=status);
 __asm__ volatile("msr fpcr, %0"::"r"(original_control):"memory");
 __asm__ volatile("msr fpsr, %0"::"r"(original_status):"memory");
 if(error)return 1;
 atomic_store(&ready,0);atomic_store(&destructors,0);atomic_store(&failed,0);atomic_store(&abandon,0);
 if(pthread_key_create(&check_key,cleanup)!=0)return 2;
 uint64_t saved=tls_value;tls_value=0x1122334455667788ull;
 struct check_context contexts[2]={{0xabcdef9876543210ull,&tls_value},{0x1020304050607080ull,&tls_value}};
 pthread_t threads[2];unsigned created=0;
 for(;created<2;created++) {
  if(pthread_create(&threads[created],NULL,check_thread,&contexts[created])!=0)break;
 }
 if(created<2)atomic_store(&abandon,1);
 for(unsigned i=0;i<created;i++)if(pthread_join(threads[i],NULL)!=0)error=1;
 if(created!=2 || atomic_load(&failed) || atomic_load(&destructors)!=2 || tls_value!=0x1122334455667788ull)error=1;
 tls_value=saved;
 if(pthread_key_delete(check_key)!=0)error=1;
 return error?3:0;
}

#else
int scarlet_agx_runtime_check(void);
int scarlet_agx_runtime_check(void) { return 4; }
#endif
