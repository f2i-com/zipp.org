/* ZIPP PHP runtime - parameter names of the built-in functions, for calls with named arguments. Apache-2.0. */
(function (R) {
    "use strict";
    const rt = R.__rt;
    // `function:parameter,parameter` as PHP's own signatures name them.
    const NAMES = `
        abs:num acos:num acosh:num addcslashes:string,characters addslashes:string array_all:array,callback
        array_any:array,callback array_change_key_case:array,case array_chunk:array,length,preserve_keys
        array_column:array,column_key,index_key array_combine:keys,values array_count_values:array
        array_diff:array,arrays array_diff_assoc:array,arrays array_diff_key:array,arrays
        array_fill:start_index,count,value array_fill_keys:keys,value array_filter:array,callback,mode
        array_find:array,callback array_find_key:array,callback array_flip:array array_intersect:array,arrays
        array_intersect_assoc:array,arrays array_intersect_key:array,arrays array_is_list:array
        array_key_exists:key,array array_key_first:array array_key_last:array array_keys:array,filter_value,strict
        array_map:callback,array,arrays array_merge:arrays array_merge_recursive:arrays array_multisort:array,rest
        array_pad:array,length,value array_pop:array array_product:array array_push:array,values array_rand:array,num
        array_reduce:array,callback,initial array_replace:array,replacements
        array_replace_recursive:array,replacements array_reverse:array,preserve_keys
        array_search:needle,haystack,strict array_shift:array array_slice:array,offset,length,preserve_keys
        array_splice:array,offset,length,replacement array_sum:array array_unique:array,flags
        array_unshift:array,values array_values:array array_walk:array,callback,arg
        array_walk_recursive:array,callback,arg arsort:array,flags asin:num asinh:num asort:array,flags
        assert:assertion,description atan:num atan2:y,x atanh:num base64_decode:string,strict base64_encode:string
        base_convert:num,from_base,to_base basename:path,suffix bin2hex:string bindec:binary_string boolval:value
        call_user_func:callback,args call_user_func_array:callback,args ceil:num checkdate:month,day,year
        chmod:filename,permissions chop:string,characters chr:codepoint chunk_split:string,length,separator
        class_alias:class,alias,autoload class_exists:class,autoload class_implements:object_or_class,autoload
        class_parents:object_or_class,autoload class_uses:object_or_class,autoload
        clearstatcache:clear_realpath_cache,filename constant:name copy:from,to,context cos:num cosh:num
        count:value,mode crc32:string ctype_alnum:text ctype_alpha:text ctype_cntrl:text ctype_digit:text
        ctype_graph:text ctype_lower:text ctype_print:text ctype_punct:text ctype_space:text ctype_upper:text
        ctype_xdigit:text current:array date:format,timestamp date_create:datetime,timezone
        date_create_immutable:datetime,timezone date_default_timezone_set:timezoneId date_format:object,format
        debug_backtrace:options,limit decbin:num dechex:num decoct:num define:constant_name,value,case_insensitive
        defined:constant_name deg2rad:num dirname:path,levels doubleval:value end:array enum_exists:enum,autoload
        error_log:message,message_type,destination,additional_headers error_reporting:error_level exp:num
        explode:separator,string,limit expm1:num extension_loaded:extension extract:array,flags,prefix fclose:stream fdiv:num1,num2 feof:stream
        fflush:stream fgets:stream,length file:filename,flags,context file_exists:filename
        file_get_contents:filename,use_include_path,context,offset,length
        file_put_contents:filename,data,flags,context filemtime:filename filesize:filename
        filter_var:value,filter,options floatval:value flock:stream,operation,would_block floor:num fmod:num1,num2
        fopen:filename,mode,use_include_path,context fpassthru:stream fpow:num,exponent fputs:stream,data,length
        fread:stream,length fseek:stream,offset,whence fstat:stream ftell:stream ftruncate:stream,size
        function_exists:function fwrite:stream,data,length get_class:object get_class_methods:object_or_class
        get_class_vars:class get_debug_type:value get_loaded_extensions:zend_extensions get_object_vars:object
        get_parent_class:object_or_class get_resource_id:resource get_resource_type:resource getenv:name,local_only
        getimagesize:filename,image_info getimagesizefromstring:string,image_info gettype:value glob:pattern,flags
        gmdate:format,timestamp hash:algo,data,binary,options hash_equals:known_string,user_string
        hash_hmac:algo,data,key,binary header:header,replace,response_code header_remove:name
        headers_sent:filename,line hex2bin:string hexdec:hex_string hrtime:as_number
        html_entity_decode:string,flags,encoding htmlentities:string,flags,encoding,double_encode
        htmlspecialchars:string,flags,encoding,double_encode htmlspecialchars_decode:string,flags
        http_build_query:data,numeric_prefix,arg_separator,encoding_type http_response_code:response_code hypot:x,y
        iconv:from_encoding,to_encoding,string ignore_user_abort:enable image_type_to_extension:image_type,include_dot
        image_type_to_mime_type:image_type imagealphablending:image,enable imagecolorallocate:image,red,green,blue
        imagecolorallocatealpha:image,red,green,blue,alpha imagecolorat:image,x,y
        imagecopy:dst_image,src_image,dst_x,dst_y,src_x,src_y,src_width,src_height
        imagecopyresampled:dst_image,src_image,dst_x,dst_y,src_x,src_y,dst_width,dst_height,src_width,src_height
        imagecopyresized:dst_image,src_image,dst_x,dst_y,src_x,src_y,dst_width,dst_height,src_width,src_height
        imagecreatefrombmp:filename imagecreatefromgif:filename imagecreatefromjpeg:filename
        imagecreatefrompng:filename imagecreatefromstring:data imagecreatefromwebp:filename
        imagecreatetruecolor:width,height imagedestroy:image imagefill:image,x,y,color
        imagefilledrectangle:image,x1,y1,x2,y2,color imageflip:image,mode imagejpeg:image,file,quality
        imagepng:image,file,quality,filters imagerotate:image,angle,background_color imagesavealpha:image,enable
        imagesetpixel:image,x,y,color imagesx:image imagesy:image implode:separator,array
        in_array:needle,haystack,strict ini_get:option ini_parse_quantity:shorthand ini_restore:option
        ini_set:option,value intdiv:num1,num2 interface_exists:interface,autoload intval:value,base
        is_a:object_or_class,class,allow_string is_array:value is_bool:value
        is_callable:value,syntax_only,callable_name is_countable:value is_dir:filename is_double:value
        is_executable:filename is_file:filename is_finite:num is_float:value is_infinite:num is_int:value
        is_integer:value is_iterable:value is_link:filename is_long:value is_nan:num is_null:value is_numeric:value
        is_object:value is_readable:filename is_resource:value is_scalar:value is_string:value
        is_subclass_of:object_or_class,class,allow_string is_writable:filename iterator_count:iterator
        iterator_to_array:iterator,preserve_keys join:separator,array json_decode:json,associative,depth,flags
        json_encode:value,flags,depth json_validate:json,depth,flags key:array key_exists:key,array krsort:array,flags
        ksort:array,flags lcfirst:string log:num,base log10:num log1p:num lstat:filename ltrim:string,characters
        max:value,values mb_check_encoding:value,encoding mb_chr:codepoint,encoding
        mb_convert_case:string,mode,encoding mb_convert_encoding:string,to_encoding,from_encoding
        mb_detect_encoding:string,encodings,strict mb_ereg_replace:pattern,replacement,string,options
        mb_internal_encoding:encoding mb_lcfirst:string,encoding mb_ltrim:string,characters,encoding
        mb_ord:string,encoding mb_rtrim:string,characters,encoding mb_split:pattern,string,limit
        mb_str_pad:string,length,pad_string,pad_type,encoding mb_str_split:string,length,encoding
        mb_strimwidth:string,start,width,trim_marker,encoding mb_stripos:haystack,needle,offset,encoding
        mb_stristr:haystack,needle,before_needle,encoding mb_strlen:string,encoding
        mb_strpos:haystack,needle,offset,encoding mb_strripos:haystack,needle,offset,encoding
        mb_strrpos:haystack,needle,offset,encoding mb_strstr:haystack,needle,before_needle,encoding
        mb_strtolower:string,encoding mb_strtoupper:string,encoding mb_strwidth:string,encoding
        mb_substr:string,start,length,encoding mb_substr_count:haystack,needle,encoding
        mb_trim:string,characters,encoding mb_ucfirst:string,encoding md5:string,binary
        memory_get_peak_usage:real_usage memory_get_usage:real_usage method_exists:object_or_class,method
        microtime:as_float min:value,values mkdir:directory,permissions,recursive,context
        msgfmt_format_message:locale,pattern,values mt_rand:min,max mysqli_affected_rows:mysql
        mysqli_begin_transaction:mysql,flags,name mysqli_close:mysql mysqli_commit:mysql,flags,name
        mysqli_connect:hostname,username,password,database,port,socket mysqli_errno:mysql mysqli_error:mysql
        mysqli_escape_string:mysql,string mysqli_fetch_array:result,mode mysqli_fetch_assoc:result
        mysqli_fetch_object:result,class,constructor_args mysqli_fetch_row:result mysqli_free_result:result
        mysqli_insert_id:mysql mysqli_num_rows:result mysqli_prepare:mysql,query mysqli_query:mysql,query,result_mode
        mysqli_real_escape_string:mysql,string mysqli_report:flags mysqli_rollback:mysql,flags,name
        mysqli_select_db:mysql,database mysqli_set_charset:mysql,charset mysqli_stmt_bind_param:statement,types,vars
        mysqli_stmt_close:statement mysqli_stmt_execute:statement,params mysqli_stmt_get_result:statement
        natcasesort:array natsort:array next:array nl2br:string,use_xhtml
        number_format:num,decimals,decimal_separator,thousands_separator ob_start:callback,chunk_size,flags
        octdec:octal_string openssl_cipher_iv_length:cipher_algo
        openssl_decrypt:data,cipher_algo,passphrase,options,iv,tag,aad
        openssl_encrypt:data,cipher_algo,passphrase,options,iv,tag,aad,tag_length openssl_get_cipher_methods:aliases
        openssl_random_pseudo_bytes:length,strong_result ord:character pack:format,values parse_str:string,result
        parse_url:url,component password_hash:password,algo,options password_verify:password,hash pathinfo:path,flags
        pclose:handle phpversion:extension pow:num,exponent preg_filter:pattern,replacement,subject,limit,count
        preg_grep:pattern,array,flags preg_match:pattern,subject,matches,flags,offset
        preg_match_all:pattern,subject,matches,flags,offset preg_quote:str,delimiter
        preg_replace:pattern,replacement,subject,limit,count
        preg_replace_callback:pattern,callback,subject,limit,count,flags
        preg_replace_callback_array:pattern,subject,limit,count,flags preg_split:pattern,subject,limit,flags
        prev:array print_r:value,return printf:format,values property_exists:object_or_class,property
        putenv:assignment quotemeta:string rad2deg:num rand:min,max random_bytes:length random_int:min,max
        range:start,end,step rawurldecode:string rawurlencode:string readfile:filename,use_include_path,context
        realpath:path register_shutdown_function:callback,args rename:from,to,context reset:array rewind:stream
        rmdir:directory,context round:num,precision,mode rsort:array,flags rtrim:string,characters
        scandir:directory,sorting_order,context serialize:value session_cache_expire:value session_cache_limiter:value
        session_id:id session_name:name session_regenerate_id:delete_old_session
        session_set_cookie_params:lifetime_or_options,path,domain,secure,httponly session_start:options
        set_error_handler:callback,error_levels set_exception_handler:callback set_include_path:include_path
        set_time_limit:seconds setcookie:name,value,expires_or_options,path,domain,secure,httponly
        setlocale:category,locales,rest setrawcookie:name,value,expires_or_options,path,domain,secure,httponly
        sha1:string,binary shuffle:array sin:num sinh:num sizeof:value,mode sort:array,flags spl_autoload_call:class
        spl_autoload_register:callback,throw,prepend spl_autoload_unregister:callback spl_object_hash:object
        spl_object_id:object sprintf:format,values sqrt:num stat:filename str_contains:haystack,needle
        str_ends_with:haystack,needle str_ireplace:search,replace,subject,count
        str_pad:string,length,pad_string,pad_type str_repeat:string,times str_replace:search,replace,subject,count
        str_split:string,length str_starts_with:haystack,needle strcasecmp:string1,string2 strcmp:string1,string2
        strcspn:string,characters,offset,length stream_copy_to_stream:from,to,length,offset
        stream_get_contents:stream,length,offset stream_get_meta_data:stream stream_is_local:stream
        stream_resolve_include_path:filename stream_set_blocking:stream,enable strip_tags:string,allowed_tags
        stripcslashes:string stripos:haystack,needle,offset stripslashes:string strlen:string
        strnatcasecmp:string1,string2 strnatcmp:string1,string2 strncmp:string1,string2,length
        strpbrk:string,characters strpos:haystack,needle,offset strrchr:haystack,needle,before_needle strrev:string
        strrpos:haystack,needle,offset strspn:string,characters,offset,length strstr:haystack,needle,before_needle
        strtok:string,token strtolower:string strtotime:datetime,baseTimestamp strtoupper:string strtr:string,from,to
        strval:value substr:string,offset,length substr_count:haystack,needle,offset,length
        substr_replace:string,replace,offset,length tan:num tanh:num tempnam:directory,prefix
        timezone_identifiers_list:timezoneGroup,countryCode touch:filename,mtime,atime trait_exists:trait,autoload
        transliterator_create:id,direction transliterator_transliterate:transliterator,string,start,end
        trigger_error:message,error_level trim:string,characters uasort:array,callback ucfirst:string
        ucwords:string,separators uksort:array,callback uniqid:prefix,more_entropy unlink:filename,context
        unpack:format,string,offset unserialize:data,options urldecode:string urlencode:string
        user_error:message,error_level usort:array,callback utf8_decode:string utf8_encode:string
        var_dump:value,values var_export:value,return version_compare:version1,version2,operator vprintf:format,values
        vsprintf:format,values
    `;
    let table = null;
    // The parameter names of a built-in function, or null if they are not known.
    rt.builtinParams = function (name) {
        if (table === null) {
            table = new Map();
            for (const item of NAMES.trim().split(/\s+/)) {
                const at = item.indexOf(":");
                table.set(item.slice(0, at), item.slice(at + 1).split(","));
            }
        }
        return table.get(name.toLowerCase()) || null;
    };
})(__zipp_php);
